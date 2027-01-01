// SPDX-License-Identifier: AGPL-3.0-or-later
//! Jobs through the API (RFC 0002): the runs a push started, their logs, starting them again and stopping them; the
//! secrets of environments, which no one reads back; the tokens that let runners in – and below `/api/v1/queue` the
//! routes runners use, kernoid's protocol (KPR 0018, 4), which `plektaro runner` and `kernoid-runner` speak.

use std::{sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    body::{Body, Bytes},
    extract::{Path, Query, Request, State},
    http::{HeaderMap, Method, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use kernoid_platform::jobs::{
    Claimed,
    runner::{
        Finish, Handed, Handover, Logs, Recipient, Registered, Registration, Results, RunnerOptions, Runners,
        Unavailable, router_with_handover,
    },
    worker::BoxFuture,
};
use serde::{Deserialize, Serialize};
use tower::ServiceExt;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use plektaro_core::Repo;
use plektaro_service::{
    AppError, JobLine, JobResult, JobRun, JobState, Jobs, LEASE, ObjectStream, Permission, Role, RunnerToken, Started,
    while_sent,
};

use crate::{
    ApiError, Caller, Problem, Shared,
    browse::{may, readable},
};

/// How long a runner's question for a job waits for one. Kernoid's runner allows for 50 seconds; a proxy in between may
/// not.
const POLL: Duration = Duration::from_secs(25);

/// Where a job stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum JobStateView {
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

impl From<JobState> for JobStateView {
    fn from(state: JobState) -> Self {
        match state {
            JobState::Blocked => JobStateView::Blocked,
            JobState::Waiting => JobStateView::Waiting,
            JobState::Ready => JobStateView::Ready,
            JobState::Running => JobStateView::Running,
            JobState::Done => JobStateView::Done,
            JobState::Failed => JobStateView::Failed,
            JobState::Cancelled => JobStateView::Cancelled,
            JobState::Skipped => JobStateView::Skipped,
        }
    }
}

/// A job of a run.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct JobView {
    /// Its name in `.plektaro/ci.toml`.
    pub title: String,
    /// The environment it deploys to.
    pub environment: Option<String>,
    /// Where it stands.
    pub state: JobStateView,
    /// Its deployment, `sha256:…`: the request in the work's log that approvals name.
    pub request: Option<String>,
    /// Why it did not end well.
    pub error: Option<String>,
    /// When a runner took it, in seconds since 1970.
    pub started: Option<i64>,
    /// When it ended, in seconds since 1970.
    pub finished: Option<i64>,
    /// The files it built, if it ended well.
    pub results: Vec<ResultView>,
    /// The job of another repository that says what it runs.
    pub shared: Option<SharedView>,
}

/// A job of another repository on this server, at a commit.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SharedView {
    /// The repository, `<owner>/<name>`.
    pub repository: String,
    /// The commit whose `.plektaro/shared.toml` has it.
    pub commit: String,
    /// Its name there.
    pub job: String,
}

impl From<plektaro_service::Shared> for SharedView {
    fn from(shared: plektaro_service::Shared) -> Self {
        SharedView { repository: shared.repository, commit: shared.commit, job: shared.job }
    }
}

/// What started a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum RunEventView {
    /// A push.
    Push,
    /// A pull request that was opened, or moved.
    Pull,
    /// The time its jobs name.
    Schedule,
    /// A person.
    Manual,
}

/// A file a job built.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ResultView {
    /// Its name: its path in `.plektaro/ci.toml` with `/` as `_`.
    pub name: String,
    /// The SHA-256 of its bytes, in lower-case hexadecimal.
    pub sha256: String,
    /// Its size in bytes.
    pub size: i64,
    /// Whether its time was over, and it is gone.
    pub removed: bool,
}

impl From<JobResult> for ResultView {
    fn from(JobResult { name, sha256, size, removed }: JobResult) -> Self {
        ResultView { name, sha256, size, removed }
    }
}

/// The jobs something started.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct JobRunView {
    /// Its number in the repository.
    pub number: i64,
    /// What started it.
    pub event: RunEventView,
    /// The job a person started, or the cron expression whose time came.
    pub selected: Option<String>,
    /// The ref that was pushed, or that it was started at; the branch of a pull request.
    pub reference: String,
    /// The number of the pull request it is of, if it is of one.
    pub pull: Option<i64>,
    /// The full name of the ref that pull request is to be brought into.
    pub base: Option<String>,
    /// Whether it was stopped as its branch had moved on.
    pub superseded: bool,
    /// The commit.
    pub commit: String,
    /// Who pushed or started it; of a schedule, whose push brought the commit.
    pub by: Option<String>,
    /// What is wrong with `.plektaro/ci.toml`, if something is: then it has no jobs.
    pub error: Option<String>,
    /// When, in seconds since 1970.
    pub created: i64,
    /// Its jobs, each after those it needs.
    pub jobs: Vec<JobView>,
}

impl From<JobRun> for JobRunView {
    fn from(run: JobRun) -> Self {
        let jobs = run.jobs.into_iter().map(|job| JobView {
            title: job.title,
            environment: job.environment,
            state: job.state.into(),
            request: job.request,
            error: job.error,
            started: job.started.map(|at| at / 1000),
            finished: job.finished.map(|at| at / 1000),
            results: job.results.into_iter().map(ResultView::from).collect(),
            shared: job.shared.map(SharedView::from),
        });
        let (event, selected, of) = match run.started {
            Started::Push { .. } => (RunEventView::Push, None, None),
            Started::Pull(pull) => (RunEventView::Pull, None, Some((pull.number, pull.base))),
            Started::Schedule(cron) => (RunEventView::Schedule, Some(cron), None),
            Started::Manual(job) => (RunEventView::Manual, Some(job), None),
        };
        let (pull, base) = of.unzip();
        JobRunView {
            event,
            selected,
            number: run.number,
            pull,
            base,
            superseded: run.superseded,
            reference: run.reference,
            commit: run.commit,
            by: run.by,
            error: run.error,
            created: run.created / 1000,
            jobs: jobs.collect(),
        }
    }
}

/// A line of a job's log.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LogLineView {
    /// Its place in the log: it grows, but not by one where the job was tried again.
    pub seq: i64,
    /// When, in seconds since 1970.
    pub at: i64,
    /// `stdout`, `stderr`, or `event` for what the runner says itself.
    pub stream: String,
    /// The line, without the job's secrets.
    pub text: String,
}

impl From<JobLine> for LogLineView {
    fn from(line: JobLine) -> Self {
        LogLineView { seq: line.seq, at: line.at / 1000, stream: line.stream, text: line.line }
    }
}

/// A secret of an environment: its name only.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SecretView {
    /// The environment.
    pub environment: String,
    /// Its name, and that of the variable a job finds it in.
    pub name: String,
    /// When it was set, in seconds since 1970.
    pub updated: i64,
}

/// The value of a secret.
#[derive(Clone, Deserialize, ToSchema)]
pub struct NewSecret {
    /// The value: text of at most 48 KiB. No one can read it back.
    pub value: String,
}

/// A runner.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RunnerView {
    /// Its name.
    pub name: String,
    /// What it offers.
    pub capabilities: Vec<String>,
    /// How it runs jobs: `process`, `container`.
    pub kinds: Vec<String>,
    /// When it last asked for a job, in seconds since 1970.
    pub last_seen: i64,
}

/// What lets runners in.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RunnerTokenView {
    /// Its id.
    pub id: String,
    /// What it is called.
    pub title: String,
    /// Whether its runners get only jobs that deploy, once approved.
    pub deployments: bool,
    /// When it was made, in seconds since 1970.
    pub created: i64,
    /// The runners that use it.
    pub runners: Vec<RunnerView>,
    /// The token itself – only in the answer that made it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl From<RunnerToken> for RunnerTokenView {
    fn from(found: RunnerToken) -> Self {
        let runners = found.runners.into_iter().map(|runner| RunnerView {
            name: runner.name,
            capabilities: runner.capabilities,
            kinds: runner.kinds,
            last_seen: runner.last_seen / 1000,
        });
        RunnerTokenView {
            id: found.id,
            title: found.title,
            deployments: found.deployments,
            created: found.created / 1000,
            runners: runners.collect(),
            token: None,
        }
    }
}

/// A token for runners to make.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct NewRunnerToken {
    /// What to call it.
    pub title: String,
    /// Give its runners only jobs that deploy to an environment, once approved.
    #[serde(default)]
    pub deployments: bool,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct RunsQuery {
    /// Only the runs of this commit.
    commit: Option<String>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct LogQuery {
    /// Only the lines after this one.
    #[serde(default)]
    after: i64,
}

fn jobs_of(shared: &Shared) -> Result<&Jobs, ApiError> {
    shared.jobs.as_ref().ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "this server runs no jobs".into()))
}

/// The jobs and the repository, for a caller with at least `needed` on it, and their handle.
async fn allowed<'a>(
    shared: &'a Shared,
    method: &Method,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    needed: Permission,
) -> Result<(&'a Jobs, Repo, Option<String>), ApiError> {
    let (repo, who) = may(shared, method, headers, owner, name, needed).await?;
    Ok((jobs_of(shared)?, repo, who))
}

/// The runs of a repository's jobs, newest first, at most 50.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/runs",
    params(("owner" = String, Path), ("name" = String, Path), RunsQuery),
    responses((status = 200, body = Vec<JobRunView>), (status = 404, body = Problem)))]
pub(crate) async fn runs(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<RunsQuery>,
) -> Result<Json<Vec<JobRunView>>, ApiError> {
    let (_, repo) = readable(&shared, &method, &headers, &owner, &name).await?;
    let runs = jobs_of(&shared)?.runs(&repo, query.commit.as_deref()).await?;
    Ok(Json(runs.into_iter().map(JobRunView::from).collect()))
}

/// A job to start by hand.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct NewRun {
    /// Its name in `.plektaro/ci.toml`; of one with variants all of them, or one as `<job>.<variant>`.
    pub job: String,
    /// The branch or tag, by its name or full name; the default branch if missing.
    #[serde(default)]
    pub reference: Option<String>,
}

/// The jobs a person may start at a branch or tag.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StartableView {
    /// The full name of the branch or tag.
    pub reference: String,
    /// The commit it stands at, whose `.plektaro/ci.toml` this is.
    pub commit: String,
    /// Their names.
    pub jobs: Vec<String>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct StartableQuery {
    /// The branch or tag; the default branch if missing.
    reference: Option<String>,
}

/// The jobs a person may start at a branch or tag: those with `on = ["manual"]`.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/startable",
    params(("owner" = String, Path), ("name" = String, Path), StartableQuery),
    responses((status = 200, body = StartableView), (status = 404, body = Problem)))]
pub(crate) async fn startable(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<StartableQuery>,
) -> Result<Json<StartableView>, ApiError> {
    let (_, repo) = readable(&shared, &method, &headers, &owner, &name).await?;
    let (reference, commit, jobs) = jobs_of(&shared)?.startable(&repo, query.reference.as_deref()).await?;
    Ok(Json(StartableView { reference, commit, jobs }))
}

/// Starts a job, with those it needs – for those who may write. It must have `on = ["manual"]`; a deployment needs its
/// approval as ever.
#[utoipa::path(post, path = "/api/v1/repos/{owner}/{name}/runs", request_body = NewRun,
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 201, body = JobRunView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn start(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(new): Json<NewRun>,
) -> Result<(StatusCode, Json<JobRunView>), ApiError> {
    let (jobs, repo, who) = allowed(&shared, &method, &headers, &owner, &name, Permission::Write).await?;
    let started = jobs.start_job(&repo, &new.job, new.reference.as_deref(), who.as_deref()).await?;
    Ok((StatusCode::CREATED, Json(jobs.run(&repo, started).await?.into())))
}

/// A run.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/runs/{number}",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 200, body = JobRunView), (status = 404, body = Problem)))]
pub(crate) async fn run(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
) -> Result<Json<JobRunView>, ApiError> {
    let (_, repo) = readable(&shared, &method, &headers, &owner, &name).await?;
    Ok(Json(jobs_of(&shared)?.run(&repo, number).await?.into()))
}

/// The log of a job, at most 2000 lines at once.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/runs/{number}/jobs/{job}/log",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path), ("job" = String, Path), LogQuery),
    responses((status = 200, body = Vec<LogLineView>), (status = 404, body = Problem)))]
pub(crate) async fn log(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, number, job)): Path<(String, String, i64, String)>,
    Query(query): Query<LogQuery>,
) -> Result<Json<Vec<LogLineView>>, ApiError> {
    let (_, repo) = readable(&shared, &method, &headers, &owner, &name).await?;
    let lines = jobs_of(&shared)?.log(&repo, number, &job, query.after).await?;
    Ok(Json(lines.into_iter().map(LogLineView::from).collect()))
}

/// A file as it comes from the store.
pub(crate) fn sent(name: &str, size: u64, content: ObjectStream) -> Response {
    // The name of a result, or of a release's file, has no character that means something here.
    let headers = [
        (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
        (header::CONTENT_LENGTH, size.to_string()),
        (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        (header::CONTENT_SECURITY_POLICY, "sandbox; default-src 'none'".to_owned()),
    ];
    (headers, Body::from_stream(content)).into_response()
}

/// A file a job built, for those who may read the repository.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/runs/{number}/jobs/{job}/results/{result}",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path), ("job" = String, Path),
        ("result" = String, Path)),
    responses((status = 200, body = Vec<u8>, content_type = "application/octet-stream"),
        (status = 404, body = Problem)))]
pub(crate) async fn result(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, number, job, result)): Path<(String, String, i64, String, String)>,
) -> Result<Response, ApiError> {
    let (_, repo) = readable(&shared, &method, &headers, &owner, &name).await?;
    let (size, content) = jobs_of(&shared)?.result(&repo, number, &job, &result).await?;
    Ok(sent(&result, size, content))
}

/// Starts the jobs of a run that is over again, as a new run – for those who may write. A deployment needs its approval
/// anew.
#[utoipa::path(post, path = "/api/v1/repos/{owner}/{name}/runs/{number}/again",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 201, body = JobRunView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn again(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
) -> Result<(StatusCode, Json<JobRunView>), ApiError> {
    let (jobs, repo, who) = allowed(&shared, &method, &headers, &owner, &name, Permission::Write).await?;
    let started = jobs.again(&repo, number, who.as_deref()).await?;
    Ok((StatusCode::CREATED, Json(jobs.run(&repo, started).await?.into())))
}

/// Stops a run – for those who may write.
#[utoipa::path(post, path = "/api/v1/repos/{owner}/{name}/runs/{number}/cancel",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 200, body = JobRunView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem)))]
pub(crate) async fn cancel(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
) -> Result<Json<JobRunView>, ApiError> {
    let (jobs, repo, _) = allowed(&shared, &method, &headers, &owner, &name, Permission::Write).await?;
    Ok(Json(jobs.cancel(&repo, number).await?.into()))
}

/// The names of the secrets of a repository's environments – for its admins.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/secrets",
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 200, body = Vec<SecretView>), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem)))]
pub(crate) async fn secrets(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> Result<Json<Vec<SecretView>>, ApiError> {
    let (jobs, repo, _) = allowed(&shared, &method, &headers, &owner, &name, Permission::Admin).await?;
    let view =
        |(environment, name, updated): (String, String, i64)| SecretView { environment, name, updated: updated / 1000 };
    Ok(Json(jobs.secrets(&repo).await?.into_iter().map(view).collect()))
}

/// Sets a secret of an environment that the rules in force name – for the repository's admins. A job gets it only once
/// its deployment there is approved.
#[utoipa::path(put, path = "/api/v1/repos/{owner}/{name}/secrets/{environment}/{secret}", request_body = NewSecret,
    params(("owner" = String, Path), ("name" = String, Path), ("environment" = String, Path), ("secret" = String, Path)),
    responses((status = 204), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn set_secret(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, environment, secret)): Path<(String, String, String, String)>,
    Json(new): Json<NewSecret>,
) -> Result<StatusCode, ApiError> {
    let (jobs, repo, _) = allowed(&shared, &method, &headers, &owner, &name, Permission::Admin).await?;
    jobs.set_secret(&repo, &environment, &secret, &new.value).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Forgets a secret – for the repository's admins.
#[utoipa::path(delete, path = "/api/v1/repos/{owner}/{name}/secrets/{environment}/{secret}",
    params(("owner" = String, Path), ("name" = String, Path), ("environment" = String, Path), ("secret" = String, Path)),
    responses((status = 204), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem)))]
pub(crate) async fn remove_secret(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, environment, secret)): Path<(String, String, String, String)>,
) -> Result<StatusCode, ApiError> {
    let (jobs, repo, _) = allowed(&shared, &method, &headers, &owner, &name, Permission::Admin).await?;
    jobs.remove_secret(&repo, &environment, &secret).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The jobs, if the caller decides over the runners of `owner`: the person themself, or an owner of the organisation.
async fn over_runners<'a>(
    shared: &'a Shared,
    method: &Method,
    headers: &HeaderMap,
    owner: &str,
) -> Result<&'a Jobs, ApiError> {
    let caller = shared.caller(method, headers).await?;
    let mine = match (&caller, &shared.accounts) {
        (Caller::Open, _) => Repo::new(owner, "any").is_ok(),
        (Caller::Person(account), _) if account.handle == owner => true,
        (Caller::Person(account), Some(accounts)) => {
            accounts.role(owner, &account.handle).await.map_err(AppError::from)? == Some(Role::Owner)
        }
        _ => return Err(crate::unauthorized()),
    };
    match mine {
        true => jobs_of(shared),
        false => Err(ApiError(StatusCode::FORBIDDEN, format!("only {owner} decides over its runners"))),
    }
}

/// The tokens for runners of a person's or an organisation's repositories, and the runners that use them.
#[utoipa::path(get, path = "/api/v1/owners/{owner}/runners", params(("owner" = String, Path)),
    responses((status = 200, body = Vec<RunnerTokenView>), (status = 401, body = Problem), (status = 403, body = Problem)))]
pub(crate) async fn runners(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path(owner): Path<String>,
) -> Result<Json<Vec<RunnerTokenView>>, ApiError> {
    let jobs = over_runners(&shared, &method, &headers, &owner).await?;
    Ok(Json(jobs.runner_tokens(&owner).await?.into_iter().map(RunnerTokenView::from).collect()))
}

/// Makes a token for runners of a person's or an organisation's repositories; its answer is the one time it is shown.
#[utoipa::path(post, path = "/api/v1/owners/{owner}/runners", request_body = NewRunnerToken,
    params(("owner" = String, Path)),
    responses((status = 201, body = RunnerTokenView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 422, body = Problem)))]
pub(crate) async fn add_runner_token(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path(owner): Path<String>,
    Json(new): Json<NewRunnerToken>,
) -> Result<(StatusCode, Json<RunnerTokenView>), ApiError> {
    let jobs = over_runners(&shared, &method, &headers, &owner).await?;
    let (made, token) = jobs.add_runner_token(&owner, &new.title, new.deployments).await?;
    Ok((StatusCode::CREATED, Json(RunnerTokenView { token: Some(token), ..made.into() })))
}

/// Removes a token for runners: those that use it get no more jobs, and lose those they run.
#[utoipa::path(delete, path = "/api/v1/owners/{owner}/runners/{id}",
    params(("owner" = String, Path), ("id" = String, Path)),
    responses((status = 204), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem)))]
pub(crate) async fn remove_runner_token(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let jobs = over_runners(&shared, &method, &headers, &owner).await?;
    jobs.remove_runner_token(&owner, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// What runners ask (KPR 0018, 4.2). Not in the API's description: it is kernoid's to describe – and its routes answer,
// behind these, which know what the queue does not: a runner's token, and what must not show in a log.

/// How plektaro's jobs stand behind kernoid's routes.
struct Door(Jobs);

/// The id of the runner's token a request carries, and its account.
async fn runner(jobs: &Jobs, headers: &HeaderMap) -> Result<(String, String), ApiError> {
    let found = match crate::token(headers) {
        Some(token) => jobs.runner_token(&token).await?,
        None => None,
    };
    found.ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "no token of a runner".into()))
}

impl Runners for Door {
    fn account<'a>(&'a self, headers: &'a HeaderMap) -> BoxFuture<'a, Result<Option<String>, Unavailable>> {
        Box::pin(async move {
            match runner(&self.0, headers).await {
                Ok((_, account)) => Ok(Some(account)),
                Err(ApiError(StatusCode::UNAUTHORIZED, _)) => Ok(None),
                Err(_) => Err(Unavailable),
            }
        })
    }
}

impl Handover for Door {
    fn hand_over<'a>(&'a self, job: &'a Claimed, to: &'a Recipient) -> BoxFuture<'a, Handed> {
        Box::pin(self.0.hand_over(job, &to.account))
    }
}

impl Results for Door {
    fn put<'a>(&'a self, job: Uuid, name: &'a str, bytes: Bytes) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            // The runner is told only that it failed.
            self.0.put_result(job, name, bytes).await.map_err(|error| {
                eprintln!("plektaro: the result {name}: {error}");
                error.to_string()
            })
        })
    }
}

/// Kernoid's routes for runners, over the queue of `jobs`.
pub(crate) fn queue_routes(jobs: &Jobs) -> Router {
    let door = Arc::new(Door(jobs.clone()));
    let options = RunnerOptions { lease: LEASE, long_poll: POLL, ..RunnerOptions::default() };
    Router::new()
        .nest("/queue", router_with_handover(jobs.queue().clone(), door.clone(), door.clone(), door, options))
        .layer(Extension(jobs.stopping()))
}

/// Has kernoid's routes answer a request, with `body`.
async fn pass_on(shared: &Shared, from: Parts, body: Body) -> Result<Response, ApiError> {
    let routes =
        shared.queue.clone().ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "this server runs no jobs".into()))?;
    // A request of its own: what the routes here noted of theirs, the parameters of its path, is not the others'.
    let mut request = Request::new(body);
    *request.method_mut() = from.method;
    *request.uri_mut() = from.uri;
    *request.headers_mut() = from.headers;
    request.headers_mut().remove(header::CONTENT_LENGTH);
    match routes.oneshot(request).await {
        Ok(answer) => Ok(answer),
        Err(never) => match never {},
    }
}

fn json_body(value: &impl Serialize) -> Result<Body, ApiError> {
    let text = serde_json::to_vec(value).map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Body::from(text))
}

pub(crate) async fn register(
    State(shared): State<Shared>,
    headers: HeaderMap,
    Json(new): Json<Registration>,
) -> Result<Json<Registered>, ApiError> {
    let jobs = jobs_of(&shared)?;
    let (token, account) = runner(jobs, &headers).await?;
    Ok(Json(Registered { id: jobs.register(&token, &account, &new).await? }))
}

/// A claim or a sign of life.
pub(crate) async fn ask(State(shared): State<Shared>, request: Request) -> Result<Response, ApiError> {
    let (from, body) = request.into_parts();
    pass_on(&shared, from, body).await
}

/// How many results are taken at once: kernoid's route holds each in memory, up to 256 MiB.
static RESULTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);

/// A file a job built. Only the runner that has the job gets so far as to send it.
pub(crate) async fn put_result(
    State(shared): State<Shared>,
    Path((job, _)): Path<(Uuid, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    let (from, body) = request.into_parts();
    let jobs = jobs_of(&shared)?;
    let (_, account) = runner(jobs, &from.headers).await?;
    let holds = jobs.queue().runner_holding(job, &account).await;
    match holds.map_err(|error| ApiError(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))? {
        Some(_) => {}
        None => return Err(ApiError(StatusCode::CONFLICT, "no runner of this token has the job".into())),
    }
    // The account of a token for deployments has more to its name than the owner's.
    let owner = account.split('#').next().unwrap_or_default();
    let size = from.headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse().ok()).unwrap_or(0);
    shared.git()?.room_for(owner, size).await?;
    let _place = RESULTS.acquire().await.expect("never closed");
    pass_on(&shared, from, Body::from_stream(while_sent(body.into_data_stream()))).await
}

/// A file another job built, for the running job whose token asks: one it is handed.
pub(crate) async fn input(
    State(shared): State<Shared>,
    headers: HeaderMap,
    Path((job, name)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let token = crate::token(&headers).unwrap_or_default();
    let found = jobs_of(&shared)?.input(&token, &job, &name).await?;
    let (size, content) =
        found.ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "no token of a running job".into()))?;
    Ok(sent(&name, size, content))
}

/// Lines of a job's output, kept without its secrets.
pub(crate) async fn append(
    State(shared): State<Shared>,
    Path(job): Path<Uuid>,
    from: Parts,
    Json(mut logs): Json<Logs>,
) -> Result<Response, ApiError> {
    let jobs = jobs_of(&shared)?;
    let (_, account) = runner(jobs, &from.headers).await?;
    let texts = logs.lines.iter_mut().map(|line| std::mem::take(&mut line.text)).collect();
    for (line, text) in logs.lines.iter_mut().zip(jobs.masked(job, texts).await?) {
        line.text = text;
    }
    jobs.make_room(job, &account, &mut logs.lines).await?;
    let answer = pass_on(&shared, from, json_body(&logs)?).await?;
    if answer.status().is_success() && !logs.lines.is_empty() {
        jobs.measure_log(job).await?;
    }
    Ok(answer)
}

#[derive(Debug, Deserialize)]
pub(crate) struct OfAttempt {
    attempt: Option<u32>,
}

/// How a job ended, without its secrets too.
pub(crate) async fn finish(
    State(shared): State<Shared>,
    Path(job): Path<Uuid>,
    Query(of): Query<OfAttempt>,
    from: Parts,
    Json(mut end): Json<Finish>,
) -> Result<Response, ApiError> {
    let jobs = jobs_of(&shared)?;
    let (_, account) = runner(jobs, &from.headers).await?;
    match &mut end {
        Finish::Done => jobs.said_done(job, &account, of.attempt).await?,
        Finish::Retry { reason: why, .. } | Finish::Failed { error: why } => {
            *why = jobs.masked(job, vec![std::mem::take(why)]).await?.pop().unwrap_or_default();
        }
    }
    let answer = pass_on(&shared, from, json_body(&end)?).await?;
    if answer.status().is_success() {
        // It is ended, whatever happens here: the server's rounds look, too.
        if let Err(error) = jobs.ended(job).await {
            eprintln!("plektaro: jobs: {error}");
        }
    }
    Ok(answer)
}
