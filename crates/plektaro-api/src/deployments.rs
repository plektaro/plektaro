// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deployments through the API (RFC 0001, 7.6 and 9): the environments a work's rules name, the deployments asked for
//! and whether they may go ahead, and signed requests, approvals and withdrawals.
//!
//! Everything is in the work's log; the server keeps nothing beside it. It takes a record only if the work does, if
//! it is signed by the caller's own key, and if it can count: a request for an environment of the rules in force and
//! a commit that environment takes, an approval by someone whose approval counts. Whether a deployment may go ahead is
//! the verifier's answer at the moment of asking – the same `plk verify deploy` gives a CI job.

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use plektaro_core::Repo;
use plektaro_service::{DeployOutcome, Deployment, Git, LocalWork, Outcome, Payload, Permission, Verifier};

use crate::{ApiError, Caller, Problem, Shared, browse::readable, jobs::SharedView, pulls::NewRecord};

/// The most deployments a list shows, the newest.
const SHOWN: usize = 100;

/// Where a work is deployed to, as the rules in force say.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EnvironmentView {
    /// Its name.
    pub name: String,
    /// The refs whose commits go there: a glob such as `refs/tags/v*`.
    pub commits: String,
    /// The group that approves.
    pub group: String,
    /// The persons in it.
    pub approvers: Vec<String>,
    /// How many of them must approve.
    pub threshold: u32,
    /// Whether the approval of the person who asked counts.
    pub requester_counts: bool,
    /// How long an approval holds, an ISO 8601 duration such as `PT1H`; none if for good.
    pub valid_for: Option<String>,
}

/// Where a deployment stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum DeploymentState {
    /// It may not go ahead: approvals are missing, or no longer hold.
    Waiting,
    /// It may go ahead now.
    Approved,
    /// A runner reported it deployed.
    Done,
    /// A runner reported that it failed.
    Failed,
    /// It cannot be told: the log is not complete.
    Unknown,
}

/// The CI run that asked for a deployment.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RunView {
    /// Its id in its CI system.
    pub id: String,
    /// Where to see it, as the run said – shown as a link only if it is one of the web.
    pub url: String,
}

/// A file an earlier job of the run built.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BuiltView {
    /// The job that built it.
    pub job: String,
    /// The file's name.
    pub name: String,
    /// The SHA-256 of its bytes, in lower-case hexadecimal.
    pub sha256: String,
}

/// An approval of a deployment.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApprovalView {
    /// Its event, `sha256:…`.
    pub id: String,
    /// Who signed it.
    pub signer: String,
    /// When, in seconds since 1970, by the signer's clock.
    pub created: i64,
    /// Until when it holds, RFC 3339, if it says.
    pub expires: Option<String>,
    /// Whether it was withdrawn.
    pub withdrawn: bool,
}

/// A deployment someone asked for.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeploymentView {
    /// Its `deployment_request` event, `sha256:…` – what approvals name.
    pub id: String,
    /// The environment's name.
    pub environment: String,
    /// The commit.
    pub commit: String,
    /// Who asked: a person's handle, or `work` for a run that names no one.
    pub requester: String,
    /// When, in seconds since 1970, by the signer's clock.
    pub created: i64,
    /// The CI run that asked, if one did.
    pub run: Option<RunView>,
    /// The files it is handed: an approval is of these, too.
    pub results: Vec<BuiltView>,
    /// The jobs of other repositories that its run uses, as the server's database has them: the commit names them.
    pub shared: Vec<SharedView>,
    /// Where it stands.
    pub state: DeploymentState,
    /// Why, in English.
    pub reasons: Vec<String>,
    /// Its approvals, oldest first – those that do not count, too.
    pub approvals: Vec<ApprovalView>,
}

/// A work's environments and deployments.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeploymentsView {
    /// The environments of the rules in force.
    pub environments: Vec<EnvironmentView>,
    /// The deployments asked for, newest first, at most 100.
    pub deployments: Vec<DeploymentView>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn view(verifier: &Verifier, found: Deployment, now: u64) -> DeploymentView {
    let answer = verifier.deploy(&found.request, now);
    let state = match (found.result, answer.outcome) {
        (Some(DeployOutcome::Done), _) => DeploymentState::Done,
        (Some(DeployOutcome::Failed), _) => DeploymentState::Failed,
        (None, Outcome::Valid) => DeploymentState::Approved,
        (None, Outcome::Invalid) => DeploymentState::Waiting,
        (None, Outcome::Undecidable) => DeploymentState::Unknown,
    };
    let approvals = found.approvals.into_iter().map(|a| ApprovalView {
        id: a.event.to_string(),
        signer: a.handle,
        created: (a.wall_ms / 1000) as i64,
        expires: a.expires,
        withdrawn: a.withdrawn,
    });
    DeploymentView {
        id: found.request.to_string(),
        environment: found.environment,
        commit: found.commit.strip_prefix("git:").unwrap_or(&found.commit).to_owned(),
        requester: found.requester,
        created: (found.wall_ms / 1000) as i64,
        run: found.run.map(|run| RunView { id: run.id, url: run.url }),
        results: found
            .results
            .into_iter()
            .map(|built| BuiltView { job: built.job, name: built.name, sha256: built.sha256 })
            .collect(),
        shared: Vec::new(),
        state,
        reasons: answer.reasons,
        approvals: approvals.collect(),
    }
}

fn views(work: &LocalWork) -> DeploymentsView {
    let (verifier, now) = (work.verifier(), now_ms());
    let environments = verifier.rules().map(|(_, rules)| {
        let view = |e: &plektaro_service::Environment| EnvironmentView {
            name: e.name.clone(),
            commits: e.commits.clone(),
            group: e.approvals.group.clone(),
            approvers: rules.groups.get(&e.approvals.group).cloned().unwrap_or_default(),
            threshold: e.approvals.threshold,
            requester_counts: e.approvals.requester_counts,
            valid_for: e.valid_for.clone(),
        };
        rules.environments.iter().map(view).collect()
    });
    let deployments = verifier.deployments().into_iter().rev().take(SHOWN).map(|d| view(verifier, d, now)).collect();
    DeploymentsView { environments: environments.unwrap_or_default(), deployments }
}

/// Adds to deployments what jobs of other repositories their runs use.
async fn with_shared(shared: &Shared, repo: &Repo, deployments: &mut [DeploymentView]) -> Result<(), ApiError> {
    if let Some(jobs) = &shared.jobs {
        let mut found = jobs.shared_of(repo).await?;
        for deployment in deployments {
            let of = found.remove(&deployment.id).unwrap_or_default();
            deployment.shared = of.into_iter().map(SharedView::from).collect();
        }
    }
    Ok(())
}

/// Someone who may sign into a repository's work: an account that sees it, or anyone on an open server.
struct Signing<'a> {
    shared: &'a Shared,
    git: &'a Git,
    repo: Repo,
    /// The caller's handle, whose key must have signed; none on an open server.
    caller: Option<String>,
    permission: Permission,
}

async fn signing<'a>(
    shared: &'a Shared,
    method: &Method,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<Signing<'a>, ApiError> {
    let (git, repo) = readable(shared, method, headers, owner, name).await?;
    let caller = shared.caller(method, headers).await?;
    let permission = shared.permission(&caller, &repo).await?.unwrap_or(Permission::Read);
    let caller = match caller {
        Caller::Open => None,
        Caller::Person(account) => Some(account.handle),
        Caller::New(_) | Caller::Nobody => return Err(crate::unauthorized()),
    };
    Ok(Signing { shared, git, repo, caller, permission })
}

/// The record is the caller's: signed by their key.
fn own(caller: Option<&str>, signer: &str) -> Result<(), String> {
    match caller {
        Some(handle) if handle != signer => Err(format!("signed by {signer}, not by {handle}")),
        _ => Ok(()),
    }
}

impl Signing<'_> {
    /// The deployment `request` as it stands now.
    async fn deployment(&self, request: &str) -> Result<DeploymentView, ApiError> {
        let work = self.git.work(&self.repo).await?;
        let found = request.parse().ok().and_then(|id| work.verifier().deployment(&id));
        let found = found.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no deployment {request}")))?;
        let mut view = view(work.verifier(), found, now_ms());
        with_shared(self.shared, &self.repo, std::slice::from_mut(&mut view)).await?;
        Ok(view)
    }
}

/// The environments of a repository's work and the deployments asked for.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/deployments",
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 200, body = DeploymentsView), (status = 404, body = Problem)))]
pub(crate) async fn deployments(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> Result<Json<DeploymentsView>, ApiError> {
    let (git, repo) = readable(&shared, &method, &headers, &owner, &name).await?;
    let mut views = views(&git.work(&repo).await?);
    with_shared(&shared, &repo, &mut views.deployments).await?;
    Ok(Json(views))
}

/// Asks for a deployment: a `deployment_request` signed by the caller's key, for those who may write.
#[utoipa::path(post, path = "/api/v1/repos/{owner}/{name}/deployments", request_body = NewRecord,
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 201, body = DeploymentView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn request_deployment(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(new): Json<NewRecord>,
) -> Result<(StatusCode, Json<DeploymentView>), ApiError> {
    let signing = signing(&shared, &method, &headers, &owner, &name).await?;
    if signing.permission < Permission::Write {
        return Err(ApiError(StatusCode::FORBIDDEN, "this needs write on the repository".into()));
    }
    let caller = signing.caller.clone();
    let taken = signing
        .git
        .add_record(&signing.repo, new.record.into_bytes(), move |verifier, signer, payload| {
            own(caller.as_deref(), signer)?;
            match payload {
                // The person who asks is the signer: `by` is a runner's to say.
                Payload::DeploymentRequest { by: Some(by), .. } if by != signer => {
                    Err(format!("asked for by {by}, but signed by {signer}"))
                }
                Payload::DeploymentRequest { environment, commit, .. } => verifier.deployable(environment, commit),
                _ => Err("not a request for a deployment".into()),
            }
        })
        .await?;
    Ok((StatusCode::CREATED, Json(signing.deployment(&taken.id).await?)))
}

/// Approves a deployment: an `approval` of it, signed by the caller's key – by someone whose approval counts.
#[utoipa::path(post, path = "/api/v1/repos/{owner}/{name}/deployments/{request}/approvals", request_body = NewRecord,
    params(("owner" = String, Path), ("name" = String, Path), ("request" = String, Path)),
    responses((status = 201, body = DeploymentView), (status = 401, body = Problem), (status = 404, body = Problem),
        (status = 409, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn approve_deployment(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, request)): Path<(String, String, String)>,
    Json(new): Json<NewRecord>,
) -> Result<(StatusCode, Json<DeploymentView>), ApiError> {
    let signing = signing(&shared, &method, &headers, &owner, &name).await?;
    let found = signing.deployment(&request).await?;
    if matches!(found.state, DeploymentState::Done | DeploymentState::Failed) {
        return Err(ApiError(StatusCode::CONFLICT, "it is over: ask for a new deployment".into()));
    }
    let (caller, wanted) = (signing.caller.clone(), request.clone());
    signing
        .git
        .add_record(&signing.repo, new.record.into_bytes(), move |verifier, signer, payload| {
            own(caller.as_deref(), signer)?;
            match payload {
                Payload::Approval { request, .. } if *request == wanted => {
                    let id = request.parse().map_err(|_| "not an event id".to_owned())?;
                    verifier.may_approve(&id, signer).map_err(|why| format!("{signer}'s approval: {why}"))
                }
                Payload::Approval { .. } => Err("an approval of another deployment".into()),
                _ => Err("not an approval".into()),
            }
        })
        .await?;
    Ok((StatusCode::CREATED, Json(signing.deployment(&request).await?)))
}

/// Withdraws an approval of a deployment: an `approval_withdrawn` signed by the one who approved.
#[utoipa::path(post, path = "/api/v1/repos/{owner}/{name}/deployments/{request}/withdrawals", request_body = NewRecord,
    params(("owner" = String, Path), ("name" = String, Path), ("request" = String, Path)),
    responses((status = 201, body = DeploymentView), (status = 401, body = Problem), (status = 404, body = Problem),
        (status = 409, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn withdraw_approval(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, request)): Path<(String, String, String)>,
    Json(new): Json<NewRecord>,
) -> Result<(StatusCode, Json<DeploymentView>), ApiError> {
    let signing = signing(&shared, &method, &headers, &owner, &name).await?;
    let approvals = signing.deployment(&request).await?.approvals;
    let caller = signing.caller.clone();
    signing
        .git
        .add_record(&signing.repo, new.record.into_bytes(), move |_, signer, payload| {
            own(caller.as_deref(), signer)?;
            match payload {
                Payload::ApprovalWithdrawn { approval } if approvals.iter().any(|a| a.id == *approval) => Ok(()),
                Payload::ApprovalWithdrawn { .. } => Err("withdraws no approval of this deployment".into()),
                _ => Err("not a withdrawal".into()),
            }
        })
        .await?;
    Ok((StatusCode::CREATED, Json(signing.deployment(&request).await?)))
}
