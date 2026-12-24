// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issues through the API. Everyone who may read a repository sees its issues; people with an account open them and
//! comment; an issue's author and those who may write change, close and open them again; labels need write. On an open
//! server everyone may do everything, without a name.

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, StatusCode},
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use plektaro_core::Repo;
use plektaro_service::{
    AppError, Issue, IssueChange, IssueComment, IssueError, IssueFilter, IssueState, Issues, Label, Permission,
};

use crate::{ApiError, Caller, Problem, Shared, access::PermissionView, browse::readable};

/// Where an issue stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum IssueStateView {
    /// To be done.
    Open,
    /// Closed: it is done.
    Done,
    /// Closed: it will not be done.
    Dropped,
}

impl From<IssueState> for IssueStateView {
    fn from(state: IssueState) -> Self {
        match state {
            IssueState::Open => IssueStateView::Open,
            IssueState::Done => IssueStateView::Done,
            IssueState::Dropped => IssueStateView::Dropped,
        }
    }
}

impl From<IssueStateView> for IssueState {
    fn from(state: IssueStateView) -> Self {
        match state {
            IssueStateView::Open => IssueState::Open,
            IssueStateView::Done => IssueState::Done,
            IssueStateView::Dropped => IssueState::Dropped,
        }
    }
}

/// An issue.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct IssueView {
    /// Its number in the repository, which no pull request has.
    pub number: i64,
    /// What it is about.
    pub title: String,
    /// What it says.
    pub body: String,
    /// Who opened it: a handle, or `<name>@<host>` for someone elsewhere, if it was imported. None on an open server.
    pub author: Option<String>,
    /// Where it stands.
    pub state: IssueStateView,
    /// Who closed it.
    pub closed_by: Option<String>,
    /// When it was opened, in seconds since 1970.
    pub created: i64,
    /// When it last changed, in seconds since 1970.
    pub updated: i64,
    /// How many comments it has.
    pub comments: i64,
    /// Its labels, by name.
    pub labels: Vec<String>,
}

impl From<Issue> for IssueView {
    fn from(issue: Issue) -> Self {
        IssueView {
            number: issue.number,
            title: issue.title,
            body: issue.body,
            author: issue.author,
            state: issue.state.into(),
            closed_by: issue.closed_by,
            created: issue.created / 1000,
            updated: issue.updated / 1000,
            comments: issue.comments,
            labels: issue.labels,
        }
    }
}

/// A comment on an issue.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct IssueCommentView {
    /// Its id.
    pub id: i64,
    /// Who.
    pub author: Option<String>,
    /// What they said.
    pub body: String,
    /// When, in seconds since 1970.
    pub created: i64,
}

impl From<IssueComment> for IssueCommentView {
    fn from(comment: IssueComment) -> Self {
        let IssueComment { id, author, body, created } = comment;
        IssueCommentView { id, author, body, created: created / 1000 }
    }
}

/// An issue with its comments.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct IssueDetailView {
    /// The issue.
    pub issue: IssueView,
    /// Its comments, oldest first.
    pub comments: Vec<IssueCommentView>,
    /// What the caller may do with the repository.
    pub permission: Option<PermissionView>,
}

/// A label.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LabelView {
    /// Its name.
    pub name: String,
    /// Its colour: six hexadecimal digits.
    pub color: String,
    /// What it is for.
    pub description: String,
}

impl From<Label> for LabelView {
    fn from(label: Label) -> Self {
        LabelView { name: label.name, color: label.color, description: label.description }
    }
}

/// Which issues.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct Which {
    /// `open` (the default), `closed` or `all`.
    state: Option<String>,
    /// Only those with this label.
    label: Option<String>,
    /// Only those with this in their title or text.
    q: Option<String>,
    /// Only those with a lower number: the last of the page before.
    before: Option<i64>,
}

/// A new issue.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct NewIssue {
    /// What it is about: one line.
    pub title: String,
    /// What it says.
    #[serde(default)]
    pub body: String,
    /// Its labels – only from those who may write.
    #[serde(default)]
    pub labels: Vec<String>,
}

/// A change to an issue: what is given.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct IssueChangeView {
    /// A new title.
    pub title: Option<String>,
    /// A new text.
    pub body: Option<String>,
    /// `done` or `dropped` closes it, `open` opens it again.
    pub state: Option<IssueStateView>,
    /// All its labels from now on – only from those who may write.
    pub labels: Option<Vec<String>>,
}

/// A new comment.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct NewIssueComment {
    /// What it says.
    pub body: String,
}

/// How a label looks.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct LabelLook {
    /// Its colour: six hexadecimal digits.
    pub color: String,
    /// What it is for.
    #[serde(default)]
    pub description: String,
}

/// Someone allowed to see a repository, and what they may do.
struct Visitor {
    issues: Issues,
    repo: Repo,
    caller: Caller,
    permission: Permission,
}

impl Visitor {
    /// The caller's handle – someone with an account, or anyone on an open server.
    fn speaker(&self) -> Result<Option<&str>, ApiError> {
        match &self.caller {
            Caller::Open => Ok(None),
            Caller::Person(account) => Ok(Some(account.handle.as_str())),
            Caller::New(_) | Caller::Nobody => Err(crate::unauthorized()),
        }
    }

    /// The same, with write on the repository.
    fn writer(&self) -> Result<Option<&str>, ApiError> {
        let who = self.speaker()?;
        match self.permission >= Permission::Write {
            true => Ok(who),
            false => Err(ApiError(StatusCode::FORBIDDEN, "this needs write on the repository".into())),
        }
    }
}

async fn visit(
    shared: &Shared,
    method: &Method,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<Visitor, ApiError> {
    let (_, repo) = readable(shared, method, headers, owner, name).await?;
    let caller = shared.caller(method, headers).await?;
    let missing = |text: &str| ApiError(StatusCode::NOT_FOUND, text.into());
    let permission = shared.permission(&caller, &repo).await?.ok_or_else(|| missing("no such repository"))?;
    let issues = shared.pulls.as_ref().ok_or_else(|| missing("this server keeps no issues"))?.issues();
    Ok(Visitor { issues, repo, caller, permission })
}

fn failed(error: IssueError) -> ApiError {
    AppError::from(error).into()
}

/// The issues of a repository, newest first, at most 50 at once.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/issues",
    params(("owner" = String, Path), ("name" = String, Path), Which),
    responses((status = 200, body = Vec<IssueView>), (status = 404, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn issues(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(which): Query<Which>,
) -> Result<Json<Vec<IssueView>>, ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    let open = match which.state.as_deref().unwrap_or("open") {
        "open" => Some(true),
        "closed" => Some(false),
        "all" => None,
        _ => return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "state is open, closed or all".into())),
    };
    let filter = IssueFilter { open, label: which.label, text: which.q, before: which.before };
    let list = visitor.issues.list(&visitor.repo, &filter).await.map_err(failed)?;
    Ok(Json(list.into_iter().map(IssueView::from).collect()))
}

/// Opens an issue – for everyone with an account who may read.
#[utoipa::path(post, path = "/api/v1/repos/{owner}/{name}/issues", request_body = NewIssue,
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 201, body = IssueView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn create_issue(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(new): Json<NewIssue>,
) -> Result<(StatusCode, Json<IssueView>), ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    let who = if new.labels.is_empty() { visitor.speaker()? } else { visitor.writer()? };
    let made = visitor.issues.create(&visitor.repo, who, &new.title, &new.body, &new.labels).await.map_err(failed)?;
    Ok((StatusCode::CREATED, Json(made.into())))
}

/// An issue and its comments.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/issues/{number}",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 200, body = IssueDetailView), (status = 404, body = Problem)))]
pub(crate) async fn issue(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
) -> Result<Json<IssueDetailView>, ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    let issue = visitor.issues.get(&visitor.repo, number).await.map_err(failed)?;
    let comments = visitor.issues.comments(&visitor.repo, number).await.map_err(failed)?;
    Ok(Json(IssueDetailView {
        issue: issue.into(),
        comments: comments.into_iter().map(IssueCommentView::from).collect(),
        permission: Some(visitor.permission.into()),
    }))
}

/// Changes an issue, closes it or opens it again – for its author and those who may write.
#[utoipa::path(patch, path = "/api/v1/repos/{owner}/{name}/issues/{number}", request_body = IssueChangeView,
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 200, body = IssueView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn change_issue(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
    Json(change): Json<IssueChangeView>,
) -> Result<Json<IssueView>, ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    let who = visitor.speaker()?;
    let current = visitor.issues.get(&visitor.repo, number).await.map_err(failed)?;
    let author = who.is_some() && current.author.as_deref() == who;
    if !author || change.labels.is_some() {
        visitor.writer()?;
    }
    let change = IssueChange {
        title: change.title,
        body: change.body,
        state: change.state.map(IssueState::from),
        labels: change.labels,
    };
    Ok(Json(visitor.issues.change(&visitor.repo, number, who, &change).await.map_err(failed)?.into()))
}

/// Comments on an issue.
#[utoipa::path(post, path = "/api/v1/repos/{owner}/{name}/issues/{number}/comments", request_body = NewIssueComment,
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 201, body = IssueCommentView), (status = 401, body = Problem), (status = 404, body = Problem),
        (status = 422, body = Problem)))]
pub(crate) async fn comment_issue(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
    Json(new): Json<NewIssueComment>,
) -> Result<(StatusCode, Json<IssueCommentView>), ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    let who = visitor.speaker()?;
    let made = visitor.issues.comment(&visitor.repo, number, who, &new.body).await.map_err(failed)?;
    Ok((StatusCode::CREATED, Json(made.into())))
}

/// The labels of a repository's issues.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/labels",
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 200, body = Vec<LabelView>), (status = 404, body = Problem)))]
pub(crate) async fn labels(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> Result<Json<Vec<LabelView>>, ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    let labels = visitor.issues.labels(&visitor.repo).await.map_err(failed)?;
    Ok(Json(labels.into_iter().map(LabelView::from).collect()))
}

/// Makes a label or changes how it looks – for those who may write.
#[utoipa::path(put, path = "/api/v1/repos/{owner}/{name}/labels/{label}", request_body = LabelLook,
    params(("owner" = String, Path), ("name" = String, Path), ("label" = String, Path)),
    responses((status = 200, body = LabelView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn set_label(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, label)): Path<(String, String, String)>,
    Json(look): Json<LabelLook>,
) -> Result<Json<LabelView>, ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    visitor.writer()?;
    let label = Label { name: label, color: look.color, description: look.description };
    Ok(Json(visitor.issues.set_label(&visitor.repo, &label).await.map_err(failed)?.into()))
}

/// Removes a label, from its issues too – for those who may write.
#[utoipa::path(delete, path = "/api/v1/repos/{owner}/{name}/labels/{label}",
    params(("owner" = String, Path), ("name" = String, Path), ("label" = String, Path)),
    responses((status = 204), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem)))]
pub(crate) async fn remove_label(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, label)): Path<(String, String, String)>,
) -> Result<StatusCode, ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    visitor.writer()?;
    visitor.issues.remove_label(&visitor.repo, &label).await.map_err(failed)?;
    Ok(StatusCode::NO_CONTENT)
}
