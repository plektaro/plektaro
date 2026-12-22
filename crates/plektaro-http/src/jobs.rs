// SPDX-License-Identifier: AGPL-3.0-or-later
//! Jobs through the API (RFC 0002): the runs a push started, their logs, starting them again and stopping them; the
//! secrets of environments, which no one reads back; the tokens that let runners in – and below `/api/v1/queue` the
//! routes runners use, kernoid's protocol (KPR 0018, 4), which `plektaro runner` and `kernoid-runner` speak.

use std::time::Duration;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use plektaro_core::Repo;
use plektaro_service::{
    AppError, Finish, JobLine, JobRun, JobState, Jobs, NewLine, Permission, Registration, Role, RunnerToken,
};

use crate::{ApiError, Caller, Problem, Shared, browse::readable};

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
}

/// What a push started.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct JobRunView {
    /// Its number in the repository.
    pub number: i64,
    /// The ref that was pushed.
    pub reference: String,
    /// The commit.
    pub commit: String,
    /// Who pushed, or started it again.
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
        });
        JobRunView {
            number: run.number,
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
    /// Its number, from 1.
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
    let (_, repo) = readable(shared, method, headers, owner, name).await?;
    let caller = shared.caller(method, headers).await?;
    let who = match &caller {
        Caller::Open => None,
        Caller::Person(account) => Some(account.handle.clone()),
        Caller::New(_) | Caller::Nobody => return Err(crate::unauthorized()),
    };
    if shared.permission(&caller, &repo).await?.is_none_or(|has| has < needed) {
        let text = format!("this needs {} on the repository", needed.as_str());
        return Err(ApiError(StatusCode::FORBIDDEN, text));
    }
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

/// Starts the jobs of a run that is over again, as a new run – for those who may write. A deployment needs its approval
/// anew.
#[utoipa::path(post, path = "/api/v1/repos/{owner}/{name}/runs/{number}/again",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 201, body = JobRunView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 422, body = Problem)))]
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

// What runners ask (KPR 0018, 4.2). Not in the API's description: it is kernoid's to describe.

/// The jobs and the id of the runner's token a request carries.
async fn runner<'a>(shared: &'a Shared, headers: &HeaderMap) -> Result<(&'a Jobs, String), ApiError> {
    let jobs = jobs_of(shared)?;
    let token = match crate::token(headers) {
        Some(token) => jobs.runner_token(&token).await?,
        None => None,
    };
    Ok((jobs, token.ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "no token of a runner".into()))?))
}

pub(crate) async fn register(
    State(shared): State<Shared>,
    headers: HeaderMap,
    Json(new): Json<Registration>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (jobs, token) = runner(&shared, &headers).await?;
    Ok(Json(serde_json::json!({"id": jobs.register(&token, &new).await?})))
}

pub(crate) async fn claim(
    State(shared): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let (jobs, token) = runner(&shared, &headers).await?;
    Ok(match jobs.claim(&token, &id, POLL).await? {
        Some(job) => ([(axum::http::header::CACHE_CONTROL, "no-store")], Json(job)).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    })
}

pub(crate) async fn heartbeat(
    State(shared): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (jobs, token) = runner(&shared, &headers).await?;
    Ok(Json(serde_json::json!({"cancel": jobs.heartbeat(&token, &id).await?})))
}

#[derive(Debug, Deserialize)]
pub(crate) struct Lines {
    lines: Vec<NewLine>,
}

pub(crate) async fn append(
    State(shared): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(new): Json<Lines>,
) -> Result<StatusCode, ApiError> {
    let (jobs, token) = runner(&shared, &headers).await?;
    jobs.append(&token, &id, &new.lines).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn finish(
    State(shared): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(end): Json<Finish>,
) -> Result<StatusCode, ApiError> {
    let (jobs, token) = runner(&shared, &headers).await?;
    jobs.finish(&token, &id, &end).await?;
    Ok(StatusCode::NO_CONTENT)
}
