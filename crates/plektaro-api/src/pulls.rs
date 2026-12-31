// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pull requests through the API: comparing two branches, opening a pull request, commenting, reviewing and merging.
//!
//! Who may do what: everyone who may read a repository sees its pull requests; people with an account comment and
//! review (not their own pull request); write opens, merges and closes them, and their author may close and change
//! their own. On an open server everyone may do everything, without a name.
//!
//! A merge moves the base branch by a push of the server into the repository, so the work's rules decide as for every
//! push: a protected branch refuses it unless they allow the person who merges (409, with the rules' reason).
//!
//! Signed, a pull request and its reviews count for those rules too (RFC 0001, 7.4, 8.2): its author signs a
//! `proposal` with a key of the work – in the web app, a key kept in the browser – and reviewers sign `review`s of its
//! head. The server takes such a record only if the work does (the verifier finds no problem with it) and it says
//! what the request says, and adds it to `refs/plektaro/log`. A merge of a pull request with a proposal is the merge
//! of that proposal: the server signs where its head stands now (`proposal_head`), the move of the base with the
//! proposal (`ref_update`), and that it is done (`proposal_closed`) – as far as the work takes the server's key.

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, StatusCode},
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use plektaro_core::Repo;
use plektaro_service::{
    AppError, Comment, DeployOutcome, Git, Payload, Permission, Place, Pull, PullState, Pulls, Review, Side, Signature,
    Verdict, closed_by_text, merge,
};

use crate::{
    ApiError, Caller, Problem, Shared,
    browse::{CommitView, DiffView, readable},
};

/// Where a pull request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum StateView {
    /// It may be reviewed and merged.
    Open,
    /// Closed without being merged.
    Closed,
    /// Merged.
    Merged,
}

impl From<PullState> for StateView {
    fn from(state: PullState) -> Self {
        match state {
            PullState::Open => StateView::Open,
            PullState::Closed => StateView::Closed,
            PullState::Merged => StateView::Merged,
        }
    }
}

/// A pull request.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PullView {
    /// Its number in the repository.
    pub number: i64,
    /// What it is about.
    pub title: String,
    /// What it says.
    pub body: String,
    /// Who opened it; none on an open server.
    pub author: Option<String>,
    /// The branch it is to be brought into.
    pub base: String,
    /// The branch it brings.
    pub head: String,
    /// Where it stands.
    pub state: StateView,
    /// Where the head stood when it was merged or closed.
    pub head_commit: Option<String>,
    /// The commit that merged it.
    pub merge_commit: Option<String>,
    /// Who merged or closed it.
    pub closed_by: Option<String>,
    /// When it was opened, in seconds since 1970.
    pub created: i64,
    /// When it last changed, in seconds since 1970.
    pub updated: i64,
    /// Its proposal in the work's log, `sha256:…`, once its author signed one.
    pub proposal: Option<String>,
}

impl From<Pull> for PullView {
    fn from(pull: Pull) -> Self {
        PullView {
            number: pull.number,
            title: pull.title,
            body: pull.body,
            author: pull.author,
            base: pull.base,
            head: pull.head,
            state: pull.state.into(),
            head_commit: pull.head_commit,
            merge_commit: pull.merge_commit,
            closed_by: pull.closed_by,
            created: pull.created / 1000,
            updated: pull.updated / 1000,
            proposal: pull.proposal,
        }
    }
}

/// A verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum VerdictView {
    /// It may be merged.
    Approve,
    /// It needs changes first.
    Changes,
    /// Only a comment.
    Comment,
}

impl From<Verdict> for VerdictView {
    fn from(verdict: Verdict) -> Self {
        match verdict {
            Verdict::Approve => VerdictView::Approve,
            Verdict::Changes => VerdictView::Changes,
            Verdict::Comment => VerdictView::Comment,
        }
    }
}

impl From<VerdictView> for Verdict {
    fn from(verdict: VerdictView) -> Self {
        match verdict {
            VerdictView::Approve => Verdict::Approve,
            VerdictView::Changes => Verdict::Changes,
            VerdictView::Comment => Verdict::Comment,
        }
    }
}

/// A review.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReviewView {
    /// Its id.
    pub id: i64,
    /// Who.
    pub author: Option<String>,
    /// The verdict.
    pub verdict: VerdictView,
    /// What they said.
    pub body: String,
    /// The commit it is on – it holds for that head only.
    pub commit: String,
    /// When, in seconds since 1970.
    pub created: i64,
    /// Its `review` event in the work's log, if it is signed.
    pub event: Option<String>,
    /// The person of the work whose key signed it.
    pub signer: Option<String>,
}

impl From<Review> for ReviewView {
    fn from(review: Review) -> Self {
        ReviewView {
            id: review.id,
            author: review.author,
            verdict: review.verdict.into(),
            body: review.body,
            commit: review.commit,
            created: review.created / 1000,
            event: review.signed.as_ref().map(|s| s.event.clone()),
            signer: review.signed.map(|s| s.signer),
        }
    }
}

/// Which side of a diff a line is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SideView {
    /// The old file.
    Old,
    /// The new file.
    New,
}

/// A comment.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CommentView {
    /// Its id.
    pub id: i64,
    /// Who.
    pub author: Option<String>,
    /// What they said.
    pub body: String,
    /// The file, if on a line of the diff.
    pub path: Option<String>,
    /// The line.
    pub line: Option<i64>,
    /// On which side.
    pub side: Option<SideView>,
    /// The commit whose diff it is.
    pub commit: Option<String>,
    /// When, in seconds since 1970.
    pub created: i64,
}

impl From<Comment> for CommentView {
    fn from(comment: Comment) -> Self {
        let place = comment.place;
        CommentView {
            id: comment.id,
            author: comment.author,
            body: comment.body,
            path: place.as_ref().map(|p| p.path.clone()),
            line: place.as_ref().map(|p| p.line),
            side: place.as_ref().map(|p| match p.side {
                Side::Old => SideView::Old,
                Side::New => SideView::New,
            }),
            commit: place.map(|p| p.commit),
            created: comment.created / 1000,
        }
    }
}

/// Whether the head merges into the base.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MergeableView {
    /// Without conflicts.
    pub clean: bool,
    /// The files with conflicts.
    pub conflicts: Vec<String>,
}

/// What one branch has that another lacks.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CompareView {
    /// The commit of the base.
    pub base_commit: String,
    /// The commit of the head.
    pub head_commit: String,
    /// Their best common ancestor, if any.
    pub merge_base: Option<String>,
    /// The commits of the head the base lacks, newest first – at most 100.
    pub commits: Vec<CommitView>,
    /// How many there are in all.
    pub total: usize,
    /// Whether the head merges into the base; none if there is nothing to merge.
    pub mergeable: Option<MergeableView>,
    /// What the head changes since it left the base – only from `…/compare`; a pull request's is at `…/diff`.
    pub diff: Option<DiffView>,
}

/// A pull request with what it brings, its reviews and comments.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PullDetailView {
    /// The pull request.
    pub pull: PullView,
    /// What it brings, if its branches are still there.
    pub compare: Option<CompareView>,
    /// Its reviews, oldest first.
    pub reviews: Vec<ReviewView>,
    /// Its comments, oldest first.
    pub comments: Vec<CommentView>,
    /// What the caller may do with the repository.
    pub permission: Option<crate::access::PermissionView>,
    /// What the work's rules say to merging it; none if it is not open, or the repository has no work.
    pub rules: Option<PullRulesView>,
    /// Whether jobs of it are yet to start: those of other pull requests of its branch go first.
    #[serde(default)]
    pub jobs_wait: bool,
}

/// What the rules of the work say to merging a pull request, as it stands.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PullRulesView {
    /// The checks they ask for.
    pub checks: Vec<CheckView>,
    /// Why they would refuse a merge by the caller; none if they would not, or no one is logged in.
    pub refused: Option<String>,
}

/// A check – a job, by its name – that the rules ask for before a merge.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CheckView {
    /// Its name.
    pub name: String,
    /// How it ended last on the head, as signed into the work's log.
    pub state: CheckStateView,
}

/// How a check stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum CheckStateView {
    /// It ended well.
    Done,
    /// It did not, never ran, or was stopped.
    Failed,
    /// Nothing is known of it: it still runs, or nothing started it.
    Missing,
}

/// Two branches, tags or commits to compare.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct Compare {
    /// What to bring into: a branch, a tag or a full commit id.
    pub base: String,
    /// What to bring: a branch, a tag or a full commit id.
    pub head: String,
}

/// Which pull requests.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct Which {
    /// `open` (the default), `closed`, `merged` or `all`.
    pub state: Option<String>,
    /// Only those with a lower number: the last of the page before.
    pub before: Option<i64>,
}

/// A new pull request.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct NewPull {
    /// What it is about: one line.
    pub title: String,
    /// What it says.
    #[serde(default)]
    pub body: String,
    /// The branch to bring it into.
    pub base: String,
    /// The branch to bring.
    pub head: String,
}

/// A change to a pull request.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct PullChange {
    /// A new title.
    pub title: Option<String>,
    /// A new text.
    pub body: Option<String>,
    /// `closed` closes it, `open` opens it again.
    pub state: Option<StateView>,
}

/// How to merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum MethodView {
    /// A merge commit.
    #[default]
    Merge,
    /// One commit with every change.
    Squash,
}

/// A merge.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct MergeRequest {
    /// The full id of the head one looked at. If the branch is elsewhere by now, nothing is merged.
    pub head: String,
    /// How; a merge commit if not given.
    #[serde(default)]
    pub method: MethodView,
    /// The commit's message; one is written if not given.
    pub message: Option<String>,
}

/// A new comment: on the pull request, or with `path`, `line`, `side` and `commit` on a line of its diff.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct NewComment {
    /// What it says.
    pub body: String,
    /// The file.
    pub path: Option<String>,
    /// The line, from 1.
    pub line: Option<i64>,
    /// On which side.
    pub side: Option<SideView>,
    /// The commit whose diff it is.
    pub commit: Option<String>,
}

/// A new review of the pull request's head.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct NewReview {
    /// The full id of the head one looked at. If the branch is elsewhere by now, the review is not taken.
    pub head: String,
    /// The verdict.
    pub verdict: VerdictView,
    /// What it says; needed unless it approves.
    #[serde(default)]
    pub body: String,
    /// The same review signed: a `review` record of its proposal and head, with this verdict and text (RFC 0001,
    /// 7.4), signed by a key of the work – the caller's own on a server with accounts.
    pub record: Option<String>,
}

/// A record signed by a key of the work.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct NewRecord {
    /// The record as JSON (KPR 0013).
    pub record: String,
}

/// A key a work knows.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WorkKeyView {
    /// Its id, `sha256:…`.
    pub key: String,
    /// Whose: a person's handle, or `work` – the server's.
    pub handle: String,
    /// The device's name.
    pub device: String,
    /// Whether it was revoked.
    pub revoked: bool,
}

/// A repository's work: its log, as a device needs it to sign on top of it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WorkView {
    /// The work's id – its genesis event – if the log has one.
    pub id: Option<String>,
    /// Its name.
    pub name: Option<String>,
    /// The records of `refs/plektaro/log`, each as JSON.
    pub records: Vec<String>,
    /// The keys it knows.
    pub keys: Vec<WorkKeyView>,
}

/// A ref the rules of a work care for that its log does not account for (RFC 0003).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UnconfirmedView {
    /// Its full name.
    #[serde(rename = "ref")]
    pub reference: String,
    /// Whether the log has moves of it: then it was moved past the log, or against the rules. Otherwise it was there
    /// before them.
    pub recorded: bool,
    /// The baseline that waits for more persons and says where the ref stands now, `sha256:…`.
    pub baseline: Option<String>,
    /// How many persons agree to it.
    pub agreed: usize,
    /// How many must; 0 without one.
    pub threshold: u32,
}

/// How far a work's log accounts for its repository.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StandingView {
    /// The refs it does not account for, as far as the rules protect them or an environment takes commits from them.
    pub unconfirmed: Vec<UnconfirmedView>,
    /// Whether the repository uses SHA-1: then nothing in it can be verified.
    pub sha1: bool,
}

fn not_found(text: impl Into<String>) -> ApiError {
    ApiError(StatusCode::NOT_FOUND, text.into())
}

/// Someone allowed to see a repository, and what they may do.
struct Visitor<'a> {
    git: &'a Git,
    pulls: &'a Pulls,
    repo: Repo,
    caller: Caller,
    permission: Permission,
}

impl Visitor<'_> {
    /// The caller's handle, if they have an account.
    fn handle(&self) -> Option<&str> {
        match &self.caller {
            Caller::Person(account) => Some(account.handle.as_str()),
            _ => None,
        }
    }

    /// Whether the caller may say something: someone with an account, or anyone on an open server.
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

    /// Who makes a merge's commit: the person's name and an address that reaches no one.
    fn identity(&self) -> merge::Identity {
        match &self.caller {
            Caller::Person(account) => merge::Identity {
                name: account.name.clone().unwrap_or_else(|| account.handle.clone()),
                email: format!("{}@users.plektaro.invalid", account.handle),
            },
            _ => merge::Identity { name: "plektaro".into(), email: "open@users.plektaro.invalid".into() },
        }
    }
}

async fn visit<'a>(
    shared: &'a Shared,
    method: &Method,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<Visitor<'a>, ApiError> {
    let repo = Repo::new(owner, name).map_err(|_| not_found("no such repository"))?;
    let caller = shared.caller(method, headers).await?;
    let permission =
        shared.permission(&caller, &repo).await?.ok_or_else(|| not_found(format!("no repository {owner}/{name}")))?;
    let git = shared.git()?;
    git.references(&repo).await?;
    let pulls = shared.pulls.as_ref().ok_or_else(|| not_found("this server keeps no pull requests"))?;
    Ok(Visitor { git, pulls, repo, caller, permission })
}

/// What `head` brings into `base` (commit ids).
async fn compare_commits(
    git: &Git,
    repo: &Repo,
    base: String,
    head: String,
    check: bool,
) -> Result<CompareView, ApiError> {
    let merge_base = git.merge_base(repo, &base, &head).await?;
    let (commits, total) = git.between(repo, &base, &head).await?;
    let mergeable = match (check && total > 0, check) {
        (true, _) => Some(match git.mergeable(repo, &base, &head).await? {
            merge::Mergeable::Clean(_) => MergeableView { clean: true, conflicts: Vec::new() },
            merge::Mergeable::Conflicts(conflicts) => MergeableView { clean: false, conflicts },
        }),
        _ => None,
    };
    Ok(CompareView {
        base_commit: base,
        head_commit: head,
        merge_base,
        commits: commits.into_iter().map(CommitView::from).collect(),
        total,
        mergeable,
        diff: None,
    })
}

fn git_id(commit: &str) -> String {
    format!("git:{commit}")
}

/// The commits a pull request spans: its base and head as they stand while it is open; when merged, the base before
/// the merge and the head that was merged; when closed, the base as it stands and the head when it was closed.
async fn span(git: &Git, repo: &Repo, pull: &Pull) -> Result<Option<(String, String)>, ApiError> {
    let head = match pull.state {
        PullState::Open => git.branch(repo, &pull.head).await?,
        _ => pull.head_commit.clone(),
    };
    let base = match (pull.state, &pull.merge_commit) {
        (PullState::Merged, Some(merged)) => git.commit(repo, merged).await?.and_then(|c| c.parents.first().cloned()),
        _ => git.branch(repo, &pull.base).await?,
    };
    Ok(base.zip(head))
}

/// What one branch, tag or commit has that another lacks, and whether it merges.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/compare",
    params(("owner" = String, Path), ("name" = String, Path), Compare),
    responses((status = 200, body = CompareView), (status = 404, body = Problem)))]
pub(crate) async fn compare(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(which): Query<Compare>,
) -> Result<Json<CompareView>, ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    let (git, repo) = (visitor.git, &visitor.repo);
    let resolve = |reference: String| async move {
        git.resolve(repo, &reference).await?.ok_or_else(|| not_found(format!("no branch, tag or commit {reference}")))
    };
    let (base, head) = (resolve(which.base).await?, resolve(which.head).await?);
    let mut compared = compare_commits(git, repo, base, head, true).await?;
    let diff = git.diff(repo, compared.merge_base.as_deref(), &compared.head_commit).await?;
    compared.diff = Some(diff.into());
    Ok(Json(compared))
}

/// The pull requests of a repository, newest first, at most 50 at once.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/pulls",
    params(("owner" = String, Path), ("name" = String, Path), Which),
    responses((status = 200, body = Vec<PullView>), (status = 404, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn pulls(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(which): Query<Which>,
) -> Result<Json<Vec<PullView>>, ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    let state = match which.state.as_deref().unwrap_or("open") {
        "open" => Some(PullState::Open),
        "closed" => Some(PullState::Closed),
        "merged" => Some(PullState::Merged),
        "all" => None,
        _ => return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "state is open, closed, merged or all".into())),
    };
    let list = visitor.pulls.list(&visitor.repo, state, which.before).await.map_err(AppError::from)?;
    Ok(Json(list.into_iter().map(PullView::from).collect()))
}

/// Opens a pull request to bring one branch into another – for those who may write.
#[utoipa::path(post, path = "/api/v1/repos/{owner}/{name}/pulls", request_body = NewPull,
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 201, body = PullView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn create_pull(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(new): Json<NewPull>,
) -> Result<(StatusCode, Json<PullView>), ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    let author = visitor.writer()?;
    for branch in [&new.base, &new.head] {
        if visitor.git.branch(&visitor.repo, branch).await?.is_none() {
            return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, format!("no branch {branch}")));
        }
    }
    let pull = visitor
        .pulls
        .create(&visitor.repo, author, &new.title, &new.body, &new.base, &new.head)
        .await
        .map_err(AppError::from)?;
    start_jobs(&shared, &visitor, &pull).await;
    Ok((StatusCode::CREATED, Json(pull.into())))
}

/// Starts the jobs of a pull request that was opened, if the server runs any. It is open, whatever comes of this.
async fn start_jobs(shared: &Shared, visitor: &Visitor<'_>, pull: &Pull) {
    let Some(jobs) = &shared.jobs else { return };
    if let Err(error) = jobs.pull_opened(&visitor.repo, pull.number, visitor.handle()).await {
        eprintln!("plektaro: the jobs of pull request #{} did not start: {error}", pull.number);
    }
}

/// A pull request: what it brings, whether it merges, its reviews and comments.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/pulls/{number}",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 200, body = PullDetailView), (status = 404, body = Problem)))]
pub(crate) async fn pull(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
) -> Result<Json<PullDetailView>, ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    let (git, repo) = (visitor.git, &visitor.repo);
    let pull = visitor.pulls.get(repo, number).await.map_err(AppError::from)?;
    let compare = match span(git, repo, &pull).await? {
        Some((base, head)) => Some(compare_commits(git, repo, base, head, pull.state == PullState::Open).await?),
        None => None,
    };
    let rules = match (&compare, pull.state) {
        (Some(compare), PullState::Open) => {
            // On an open server the work itself merges.
            let who = if matches!(visitor.caller, Caller::Open) { Some("work") } else { visitor.handle() };
            asked_by_rules(git, repo, &pull, &compare.head_commit, who).await?
        }
        _ => None,
    };
    let reviews = visitor.pulls.reviews(repo, number).await.map_err(AppError::from)?;
    let comments = visitor.pulls.comments(repo, number).await.map_err(AppError::from)?;
    let jobs_wait = match &shared.jobs {
        Some(jobs) => jobs.pull_waits(repo, number).await?,
        None => false,
    };
    Ok(Json(PullDetailView {
        jobs_wait,
        pull: pull.into(),
        compare,
        reviews: reviews.into_iter().map(ReviewView::from).collect(),
        comments: comments.into_iter().map(CommentView::from).collect(),
        permission: Some(visitor.permission.into()),
        rules,
    }))
}

/// What the rules say to `handle` merging an open pull request whose head stands at `head`.
async fn asked_by_rules(
    git: &Git,
    repo: &Repo,
    pull: &Pull,
    head: &str,
    handle: Option<&str>,
) -> Result<Option<PullRulesView>, ApiError> {
    let work = git.work(repo).await?;
    let verifier = work.verifier();
    if verifier.rules().is_none() {
        return Ok(None);
    }
    let (into, head) = (format!("refs/heads/{}", pull.base), git_id(head));
    let state = |ended| match ended {
        Some(DeployOutcome::Done) => CheckStateView::Done,
        Some(DeployOutcome::Failed) => CheckStateView::Failed,
        None => CheckStateView::Missing,
    };
    let checks = verifier.checks(&into, &head);
    let proposal = pull.proposal.as_ref().and_then(|id| id.parse().ok());
    Ok(Some(PullRulesView {
        checks: checks.into_iter().map(|(name, ended)| CheckView { name, state: state(ended) }).collect(),
        refused: handle.and_then(|who| verifier.may_merge(&into, &head, who, proposal.as_ref()).err()),
    }))
}

/// What a pull request changes: from where its head left the base to its head.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/pulls/{number}/diff",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 200, body = DiffView), (status = 404, body = Problem)))]
pub(crate) async fn pull_diff(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
) -> Result<Json<DiffView>, ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    let (git, repo) = (visitor.git, &visitor.repo);
    let pull = visitor.pulls.get(repo, number).await.map_err(AppError::from)?;
    let (base, head) = span(git, repo, &pull).await?.ok_or_else(|| not_found("its branches are gone"))?;
    let from = git.merge_base(repo, &base, &head).await?;
    Ok(Json(git.diff(repo, from.as_deref(), &head).await?.into()))
}

/// Changes a pull request: its title and text, or closes and opens it again – for its author and those who may write.
#[utoipa::path(patch, path = "/api/v1/repos/{owner}/{name}/pulls/{number}", request_body = PullChange,
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 200, body = PullView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn change_pull(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
    Json(change): Json<PullChange>,
) -> Result<Json<PullView>, ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    let (pulls, repo) = (visitor.pulls, &visitor.repo);
    let who = visitor.speaker()?;
    let mut pull = pulls.get(repo, number).await.map_err(AppError::from)?;
    let author = who.is_some() && pull.author.as_deref() == who;
    if !author && visitor.permission < Permission::Write {
        return Err(ApiError(StatusCode::FORBIDDEN, "only its author and those who may write change it".into()));
    }
    if change.title.is_some() || change.body.is_some() {
        pull =
            pulls.edit(repo, number, change.title.as_deref(), change.body.as_deref()).await.map_err(AppError::from)?;
    }
    pull = match change.state {
        Some(StateView::Closed) => {
            let head = visitor.git.branch(repo, &pull.head).await?;
            pulls.close(repo, number, who, head.as_deref()).await.map_err(AppError::from)?
        }
        Some(StateView::Open) => {
            let pull = pulls.reopen(repo, number).await.map_err(AppError::from)?;
            // Its branch may have moved while it was closed.
            start_jobs(&shared, &visitor, &pull).await;
            pull
        }
        Some(StateView::Merged) => {
            return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "merge it with …/merge".into()));
        }
        None => pull,
    };
    Ok(Json(pull.into()))
}

/// Checks that `branch` is still at the commit one has `seen`: one answers for what one looked at.
fn saw(branch: &str, now: &str, seen: &str) -> Result<(), ApiError> {
    if now == seen {
        return Ok(());
    }
    let short = |id: &str| id.chars().take(10).collect::<String>();
    let why = format!("{branch} is at {} by now, not at {}: look at it again first", short(now), short(seen));
    Err(ApiError(StatusCode::CONFLICT, why))
}

/// Merges a pull request – for those who may write, and only as the work's rules allow them to move the base.
#[utoipa::path(post, path = "/api/v1/repos/{owner}/{name}/pulls/{number}/merge", request_body = MergeRequest,
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 200, body = PullView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn merge_pull(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
    Json(request): Json<MergeRequest>,
) -> Result<Json<PullView>, ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    let who = visitor.writer()?;
    let (git, pulls, repo) = (visitor.git, visitor.pulls, &visitor.repo);
    let pull = pulls.get(repo, number).await.map_err(AppError::from)?;
    if pull.state != PullState::Open {
        return Err(ApiError(StatusCode::CONFLICT, format!("pull request #{number} is {}", pull.state.as_str())));
    }
    let base = git.branch(repo, &pull.base).await?.ok_or_else(|| not_found(format!("no branch {}", pull.base)))?;
    let head = git.branch(repo, &pull.head).await?.ok_or_else(|| not_found(format!("no branch {}", pull.head)))?;
    // One merges what one saw; what is checked here is also what is merged below.
    saw(&pull.head, &head, &request.head)?;
    if git.between(repo, &base, &head).await?.1 == 0 {
        return Err(ApiError(StatusCode::CONFLICT, format!("{} has nothing that {} lacks", pull.head, pull.base)));
    }
    let message = match (request.message.as_deref().map(str::trim), request.method) {
        (Some(message), _) if !message.is_empty() => message.to_owned(),
        (_, MethodView::Merge) => format!("Merge pull request #{number} from {}\n\n{}\n", pull.head, pull.title),
        (_, MethodView::Squash) => {
            format!("{} (#{number})\n\n{}\n", pull.title, pull.body).trim_end().to_owned() + "\n"
        }
    };
    let method = match request.method {
        MethodView::Merge => merge::Method::Merge,
        MethodView::Squash => merge::Method::Squash,
    };
    if let Some(proposal) = &pull.proposal {
        // The proposal stands at the head that is merged, so that the reviews of that head count.
        let work = git.work(repo).await?;
        let stands = work.verifier().proposal(&proposal.parse().map_err(|_| AppError::Id(proposal.clone()))?);
        if stands.is_none_or(|p| p.head != git_id(&head)) {
            let moved = Payload::ProposalHead { proposal: proposal.clone(), head: git_id(&head) };
            git.server_sign(repo, moved).await?;
        }
    }
    let identity = visitor.identity();
    let proposal = pull.proposal.as_deref();
    let merged = git.merge(repo, &pull.base, &base, &head, method, &message, &identity, who, proposal).await?;
    if let Some(proposal) = proposal {
        let done = Payload::ProposalClosed { proposal: proposal.to_owned(), merged: Some(git_id(&merged)) };
        // The merge happened: a work that does not take this from the server changes nothing about it.
        if let Err(error) = git.server_sign(repo, done).await {
            eprintln!("plektaro: {owner}/{name}#{number}: proposal_closed not signed: {error}");
        }
    }
    let pull = pulls.merged(repo, number, who, &head, &merged).await.map_err(AppError::from)?;
    // On the default branch, the issues it says it closes are done. The merge happened, whatever comes of this.
    let closes = closed_by_text(&format!("{}\n{}", pull.title, pull.body));
    if !closes.is_empty()
        && git.references(repo).await?.default.as_deref() == Some(pull.base.as_str())
        && let Err(error) = pulls.issues().done(repo, &closes, who).await
    {
        eprintln!("plektaro: {owner}/{name}#{number}: its issues are not closed: {error}");
    }
    Ok(Json(pull.into()))
}

/// Comments on a pull request, or on a line of its diff.
#[utoipa::path(post, path = "/api/v1/repos/{owner}/{name}/pulls/{number}/comments", request_body = NewComment,
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 201, body = CommentView), (status = 401, body = Problem), (status = 404, body = Problem),
        (status = 422, body = Problem)))]
pub(crate) async fn comment(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
    Json(new): Json<NewComment>,
) -> Result<(StatusCode, Json<CommentView>), ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    let who = visitor.speaker()?;
    let place = match (new.path, new.line, new.side, new.commit) {
        (None, None, None, None) => None,
        (Some(path), Some(line), Some(side), Some(commit)) => Some(Place {
            path,
            line,
            side: match side {
                SideView::Old => Side::Old,
                SideView::New => Side::New,
            },
            commit,
        }),
        _ => {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "a comment on a line has path, line, side and commit".into(),
            ));
        }
    };
    let comment =
        visitor.pulls.comment(&visitor.repo, number, who, &new.body, place.as_ref()).await.map_err(AppError::from)?;
    Ok((StatusCode::CREATED, Json(comment.into())))
}

/// Reviews a pull request's head – not one's own, and only the head as it stands.
#[utoipa::path(post, path = "/api/v1/repos/{owner}/{name}/pulls/{number}/reviews", request_body = NewReview,
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 201, body = ReviewView), (status = 401, body = Problem), (status = 404, body = Problem),
        (status = 409, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn review(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
    Json(new): Json<NewReview>,
) -> Result<(StatusCode, Json<ReviewView>), ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    let who = visitor.speaker()?;
    let (git, pulls, repo) = (visitor.git, visitor.pulls, &visitor.repo);
    let pull = pulls.get(repo, number).await.map_err(AppError::from)?;
    if who.is_some() && pull.author.as_deref() == visitor.handle() && new.verdict != VerdictView::Comment {
        return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "one does not approve or reject one's own".into()));
    }
    let head = git.branch(repo, &pull.head).await?.ok_or_else(|| not_found(format!("no branch {}", pull.head)))?;
    saw(&pull.head, &head, &new.head)?;
    let verdict: Verdict = new.verdict.into();
    let signed = match new.record {
        None => None,
        Some(record) => {
            if pull.state != PullState::Open {
                return Err(AppError::from(plektaro_service::PullError::State(number, pull.state.as_str())).into());
            }
            let Some(proposal) = pull.proposal.clone() else {
                return Err(ApiError(StatusCode::CONFLICT, "its author has not signed its proposal yet".into()));
            };
            let (caller, author) = (visitor.handle().map(str::to_owned), pull.author.clone());
            let (head, body) = (git_id(&head), new.body.trim().to_owned());
            let taken = git
                .add_record(repo, record.into_bytes(), move |_, signer, payload| {
                    if let Some(handle) = &caller
                        && handle != signer
                    {
                        return Err(format!("signed by {signer}, not by {handle}"));
                    }
                    let Payload::Review { proposal: of, head: on, verdict: said, text } = payload else {
                        return Err("not a review".into());
                    };
                    if of.as_deref() != Some(proposal.as_str()) {
                        return Err("a review of another proposal".into());
                    }
                    if *on != head {
                        return Err(format!("a review of {on}, not of the head {head}"));
                    }
                    let said = serde_json::to_value(said).ok().and_then(|v| v.as_str().map(str::to_owned));
                    if said.as_deref() != Some(verdict.as_str()) || text.as_deref().unwrap_or("").trim() != body {
                        return Err("its verdict or text is not the review's".into());
                    }
                    if verdict != Verdict::Comment && author.as_deref() == Some(signer) {
                        return Err("one does not approve or reject one's own".into());
                    }
                    Ok(())
                })
                .await?;
            Some(Signature { event: taken.id, signer: taken.signer })
        }
    };
    let review =
        pulls.review(repo, number, who, verdict, &new.body, &head, signed.as_ref()).await.map_err(AppError::from)?;
    Ok((StatusCode::CREATED, Json(review.into())))
}

/// Links a pull request to its proposal in the work's log: a `proposal` record of its branches and head, signed by
/// its author with a key of the work.
#[utoipa::path(post, path = "/api/v1/repos/{owner}/{name}/pulls/{number}/proposal", request_body = NewRecord,
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 200, body = PullView), (status = 401, body = Problem), (status = 404, body = Problem),
        (status = 409, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn propose(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
    Json(new): Json<NewRecord>,
) -> Result<Json<PullView>, ApiError> {
    let visitor = visit(&shared, &method, &headers, &owner, &name).await?;
    visitor.speaker()?;
    let (git, pulls, repo) = (visitor.git, visitor.pulls, &visitor.repo);
    let pull = pulls.get(repo, number).await.map_err(AppError::from)?;
    if pull.state != PullState::Open {
        return Err(ApiError(StatusCode::CONFLICT, format!("pull request #{number} is {}", pull.state.as_str())));
    }
    if pull.proposal.is_some() {
        return Err(AppError::from(plektaro_service::PullError::Linked(number)).into());
    }
    let head = git.branch(repo, &pull.head).await?.ok_or_else(|| not_found(format!("no branch {}", pull.head)))?;
    let (author, caller) = (pull.author.clone(), visitor.handle().map(str::to_owned));
    let (from, into, head) = (format!("refs/heads/{}", pull.head), format!("refs/heads/{}", pull.base), git_id(&head));
    let taken = git
        .add_record(repo, new.record.into_bytes(), move |_, signer, payload| {
            if let Some(handle) = &caller
                && handle != signer
            {
                return Err(format!("signed by {signer}, not by {handle}"));
            }
            if author.as_deref().is_some_and(|author| author != signer) {
                return Err("a pull request's proposal is signed by its author".into());
            }
            match payload {
                Payload::Proposal { from: f, into: i, head: h, .. } if *f == from && *i == into && *h == head => Ok(()),
                Payload::Proposal { .. } => Err(format!("a proposal of {from} at {head} into {into} is wanted")),
                _ => Err("not a proposal".into()),
            }
        })
        .await?;
    let pull = pulls.link(repo, number, &taken.id).await.map_err(AppError::from)?;
    Ok(Json(pull.into()))
}

/// A repository's work: the records of its log and the keys it knows – what a device signs on top of.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/work",
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 200, body = WorkView), (status = 404, body = Problem)))]
pub(crate) async fn work(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> Result<Json<WorkView>, ApiError> {
    let (git, repo) = readable(&shared, &method, &headers, &owner, &name).await?;
    let work = git.work(&repo).await?;
    let (id, name) = work.work().unzip();
    let keys = work
        .keys()
        .into_iter()
        .map(|k| WorkKeyView { key: k.key.to_string(), handle: k.handle, device: k.device, revoked: k.revoked })
        .collect();
    Ok(Json(WorkView { id, name, records: work.records(), keys }))
}

/// How far a work's log accounts for its repository: what a baseline has to confirm. Empty without a work.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/work/standing",
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 200, body = StandingView), (status = 404, body = Problem)))]
pub(crate) async fn standing(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> Result<Json<StandingView>, ApiError> {
    let (git, repo) = readable(&shared, &method, &headers, &owner, &name).await?;
    let (unconfirmed, sha1) = git.unconfirmed(&repo).await?;
    let view = |u: plektaro_service::Unconfirmed| UnconfirmedView {
        reference: u.reference,
        recorded: u.recorded,
        baseline: u.waiting.as_ref().map(|w| w.baseline.to_string()),
        agreed: u.waiting.as_ref().map_or(0, |w| w.agreed),
        threshold: u.waiting.as_ref().map_or(0, |w| w.threshold),
    };
    Ok(Json(StandingView { unconfirmed: unconfirmed.into_iter().map(view).collect(), sha1 }))
}
