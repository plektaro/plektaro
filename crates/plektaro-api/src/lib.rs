// SPDX-License-Identifier: AGPL-3.0-or-later
//! The open API of plektaro: HTTP and JSON under `/api/v1`, described in OpenAPI (`api/openapi.json`), and the web
//! app around it, embedded into the binary. Like every interface, it works through the workspace of `plektaro-service`
//! only.
//!
//! Git's smart HTTP protocol is served at `/<owner>/<name>.git` (`info/refs`, `git-upload-pack`, `git-receive-pack`);
//! the dumb protocol is not.
//!
//! A server has accounts ([`Mode::Accounts`]): people log in with an OpenID provider (kernoid or any other, through
//! `kernoid-auth` at `/auth/…`), and git and programs send an access token (`Authorization: Basic` with the token as
//! password, or `Bearer`). Who may read and push is the permission of `plektaro-service` (organisations, teams,
//! collaborators, private repositories). [`Mode::Open`] lets everyone do
//! everything and is only for the device itself. OPEN: TLS of its own – until then, a proxy in front.

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use futures_util::StreamExt;
pub use kernoid_auth::sessions::{MemorySessions, Sessions};
use kernoid_auth::{relying::Principal, relying::RelyingParty};
pub use kernoid_auth::{relying::Settings as LoginSettings, web::Auth as Login};
use kernoid_codec::base64::STANDARD;
use kernoid_embed::{Folder, Web};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;
use utoipa::{OpenApi, ToSchema};

use plektaro_service::{
    Account, AccountError, Accounts, AppError, BlobError, Git, IssueError, JOB_TOKEN, JobError, Jobs, Permission,
    PullError, Pulls, ReleaseError, Releases, RepoInfo, Service, Workspace,
};

use access::PermissionView;
/// What the API answers, for programs that talk to it.
pub use browse::RefsView;
pub use deployments::{DeploymentState, DeploymentView, DeploymentsView};
pub use issues::{IssueDetailView, IssueStateView, IssueView};
pub use jobs::JobRunView;
pub use limits::{Limits, networks};
pub use pulls::{CheckStateView, CompareView, PullDetailView, PullView, StateView, VerdictView};
pub use releases::{ReleaseFileView, ReleaseView};
pub use scim::Directory;

/// The description of the API in OpenAPI.
#[derive(Debug, OpenApi)]
#[openapi(
    info(
        title = "plektaro",
        description = "The open API of plektaro – where every work comes together: branches, merges and signed approvals for any kind of work.",
        license(name = "MIT", identifier = "MIT")
    ),
    paths(
        repos,
        create_repo,
        access::repo_view,
        access::change_repo,
        access::collaborators,
        access::set_collaborator,
        access::remove_collaborator,
        access::create_org,
        access::org,
        access::user_orgs,
        access::members,
        access::set_member,
        access::remove_member,
        access::teams,
        access::team,
        access::put_team,
        access::remove_team,
        access::add_team_member,
        access::remove_team_member,
        access::add_team_repo,
        access::remove_team_repo,
        browse::refs,
        browse::contents,
        browse::raw,
        browse::commits,
        browse::commit,
        browse::former_ids,
        pulls::compare,
        pulls::pulls,
        pulls::create_pull,
        pulls::pull,
        pulls::pull_diff,
        pulls::change_pull,
        pulls::merge_pull,
        pulls::comment,
        pulls::review,
        pulls::propose,
        pulls::work,
        pulls::standing,
        issues::issues,
        issues::create_issue,
        issues::issue,
        issues::change_issue,
        issues::comment_issue,
        issues::labels,
        issues::set_label,
        issues::remove_label,
        deployments::deployments,
        deployments::request_deployment,
        deployments::approve_deployment,
        deployments::withdraw_approval,
        jobs::runs,
        jobs::start,
        jobs::startable,
        releases::releases,
        releases::create_release,
        releases::release,
        releases::change_release,
        releases::remove_release,
        releases::put_file,
        releases::file,
        jobs::run,
        jobs::log,
        jobs::result,
        jobs::again,
        jobs::cancel,
        jobs::secrets,
        jobs::set_secret,
        jobs::remove_secret,
        jobs::runners,
        jobs::add_runner_token,
        jobs::remove_runner_token,
        server,
        health,
        ready,
        backup,
        user,
        create_user,
        keys,
        add_key,
        remove_key,
        tokens,
        add_token,
        remove_token
    ),
    components(schemas(Problem))
)]
pub struct ApiDoc;

/// The description of the API in OpenAPI, as pretty JSON – what `api/openapi.json` holds.
pub fn openapi() -> String {
    ApiDoc::openapi().to_pretty_json().expect("the description in JSON")
}

/// A repository as the API shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RepoView {
    /// Who it belongs to.
    pub owner: String,
    /// What it is called.
    pub name: String,
    /// Where Git finds it on this server: `/<owner>/<name>.git`.
    pub path: String,
    /// Whether only those with a permission on it see it.
    pub private: bool,
    /// What the caller may do with it, where the answer is about one repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<PermissionView>,
}

impl From<plektaro_core::Repo> for RepoView {
    fn from(repo: plektaro_core::Repo) -> Self {
        let path = format!("/{}/{}.git", repo.owner, repo.name);
        RepoView { owner: repo.owner, name: repo.name, path, private: false, permission: None }
    }
}

impl From<RepoInfo> for RepoView {
    fn from(info: RepoInfo) -> Self {
        RepoView { private: info.private, ..RepoView::from(info.repo()) }
    }
}

/// A new repository.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewRepo {
    /// Who it belongs to: 1 to 64 of a–z, 0–9, `-`, `_` and `.`, starting with a letter or digit.
    pub owner: String,
    /// What it is called, by the same rule; not ending in `.git`.
    pub name: String,
    /// Whether only those with a permission on it see it; a server without accounts has no private repositories.
    #[serde(default)]
    pub private: bool,
}

/// An error: what was refused or went wrong.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Problem {
    /// What happened, in English.
    pub error: String,
}

/// An answer that went wrong: a status and what to say.
#[derive(Debug)]
pub struct ApiError(StatusCode, String);

impl From<AppError> for ApiError {
    fn from(error: AppError) -> Self {
        use plektaro_service::GitError;
        let status = match &error {
            AppError::Name(_) | AppError::Id(_) | AppError::Record(_) => StatusCode::UNPROCESSABLE_ENTITY,
            AppError::NoWork => StatusCode::CONFLICT,
            AppError::Git(GitError::NotFound(..)) => StatusCode::NOT_FOUND,
            AppError::Git(GitError::Exists(..)) => StatusCode::CONFLICT,
            AppError::Git(GitError::Invalid(_)) => StatusCode::BAD_REQUEST,
            AppError::Git(GitError::Refused(_)) => StatusCode::CONFLICT,
            AppError::Git(GitError::Busy) => StatusCode::SERVICE_UNAVAILABLE,
            AppError::Git(GitError::TooMany(_)) => StatusCode::PAYLOAD_TOO_LARGE,
            AppError::Pull(PullError::NotFound(_)) => StatusCode::NOT_FOUND,
            AppError::Pull(PullError::Exists(_) | PullError::State(..) | PullError::Linked(_)) => StatusCode::CONFLICT,
            AppError::Pull(PullError::Invalid(_)) => StatusCode::UNPROCESSABLE_ENTITY,
            AppError::Issue(IssueError::NotFound(_) | IssueError::NoLabel(_)) => StatusCode::NOT_FOUND,
            AppError::Issue(IssueError::Invalid(_)) => StatusCode::UNPROCESSABLE_ENTITY,
            AppError::Jobs(JobError::NotFound(_)) => StatusCode::NOT_FOUND,
            AppError::Jobs(JobError::Invalid(_)) => StatusCode::UNPROCESSABLE_ENTITY,
            AppError::Jobs(JobError::Full(..)) => StatusCode::CONFLICT,
            AppError::Jobs(JobError::Key(_)) => StatusCode::INTERNAL_SERVER_ERROR,
            AppError::Jobs(JobError::Blob(BlobError::NotFound)) => {
                return ApiError(StatusCode::NOT_FOUND, "the file is missing from the store".into());
            }
            AppError::Jobs(JobError::Blob(_)) => {
                eprintln!("plektaro: {error}");
                return ApiError(StatusCode::INTERNAL_SERVER_ERROR, "the server's store of results failed".into());
            }
            AppError::Release(
                ReleaseError::NotFound(_) | ReleaseError::NoFile(_) | ReleaseError::Blob(BlobError::NotFound),
            ) => StatusCode::NOT_FOUND,
            AppError::Release(ReleaseError::Exists(_) | ReleaseError::Published(_)) => StatusCode::CONFLICT,
            AppError::Release(ReleaseError::Blob(BlobError::TooLarge(_))) => StatusCode::PAYLOAD_TOO_LARGE,
            AppError::Release(
                ReleaseError::NoTag(_)
                | ReleaseError::Invalid(_)
                | ReleaseError::Blob(BlobError::Id(_) | BlobError::Mismatch(_)),
            ) => StatusCode::UNPROCESSABLE_ENTITY,
            AppError::Release(ReleaseError::Blob(BlobError::Store(_))) => {
                eprintln!("plektaro: {error}");
                return ApiError(StatusCode::INTERNAL_SERVER_ERROR, "the server's store of files failed".into());
            }
            AppError::Full(..) => StatusCode::INSUFFICIENT_STORAGE,
            AppError::NoRepositories => StatusCode::SERVICE_UNAVAILABLE,
            AppError::Account(
                AccountError::Handle(_)
                | AccountError::Reserved(_)
                | AccountError::Key(_)
                | AccountError::Title
                | AccountError::KeyTaken,
            ) => StatusCode::UNPROCESSABLE_ENTITY,
            AppError::Account(AccountError::NotPerson(_) | AccountError::NotMember(..)) => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            AppError::Account(
                AccountError::Taken(_)
                | AccountError::HasAccount(_)
                | AccountError::LastOwner(_)
                | AccountError::RepoExists(..),
            ) => StatusCode::CONFLICT,
            AppError::Account(AccountError::Forbidden(_) | AccountError::Blocked(_) | AccountError::Inactive) => {
                StatusCode::FORBIDDEN
            }
            AppError::Account(
                AccountError::NoAccount(_)
                | AccountError::NotFound(..)
                | AccountError::NoOrg(_)
                | AccountError::NoTeam(_)
                | AccountError::NoRepo(..)
                | AccountError::NotCollaborator(_),
            ) => StatusCode::NOT_FOUND,
            AppError::Git(GitError::Git(_) | GitError::OldGit(_) | GitError::Io(_))
            | AppError::Work(_)
            | AppError::Account(AccountError::Import(_)) => StatusCode::INTERNAL_SERVER_ERROR,
            // What the database says stays in the server's log.
            AppError::Account(AccountError::Database(_) | AccountError::Open(_))
            | AppError::Pull(PullError::Database(_))
            | AppError::Issue(IssueError::Database(_))
            | AppError::Release(ReleaseError::Database(_))
            | AppError::Jobs(JobError::Database(_) | JobError::Queue(_)) => {
                eprintln!("plektaro: {error}");
                return ApiError(StatusCode::INTERNAL_SERVER_ERROR, "the server's database failed".into());
            }
        };
        ApiError(status, error.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(Problem { error: self.1 })).into_response()
    }
}

/// Who may do what on a server.
#[derive(Debug, Clone)]
pub enum Mode {
    /// Everyone may do everything – only for a server on the device itself.
    Open,
    /// People have `accounts`; `login` is their OpenID provider, if the server has one – without it, only the
    /// accounts its operator makes (`plektaro account`) log in, with tokens and SSH keys.
    Accounts { accounts: Accounts, login: Option<Login> },
}

impl Mode {
    /// `accounts` that log in with the OpenID provider of `settings`, keeping their sessions in `sessions`
    /// ([`sessions::open`] for the accounts' database).
    pub fn with_login(
        accounts: Accounts,
        settings: LoginSettings,
        sessions: Arc<dyn Sessions>,
    ) -> Result<Self, String> {
        let relying = RelyingParty::new(settings).map_err(|error| error.to_string())?;
        Ok(Mode::Accounts { accounts, login: Some(Login::new(relying, sessions)) })
    }
}

/// The state of the server: one workspace, and its repositories if it has them.
#[derive(Debug, Clone)]
struct Shared {
    workspace: Arc<Workspace>,
    git: Option<Git>,
    /// The accounts, unless the server is open.
    accounts: Option<Accounts>,
    login: Option<Login>,
    /// Git LFS, if the server has it.
    lfs: Option<plektaro_service::Lfs>,
    /// The pull requests, if the server keeps them – in its database, open or not.
    pulls: Option<Pulls>,
    /// The jobs, if the server runs any.
    jobs: Option<Jobs>,
    /// The releases, if the server keeps them.
    releases: Option<Releases>,
    /// What commits were called before their repository was converted.
    former: Option<plektaro_service::FormerIds>,
    /// Kernoid's routes for the runners of `jobs`.
    queue: Option<Router>,
}

/// Who sent a request.
#[derive(Debug, Clone)]
enum Caller {
    /// The server is open: anyone may do anything.
    Open,
    /// Not logged in.
    Nobody,
    /// Logged in with the OpenID provider, without an account yet.
    New(Principal),
    /// Someone with an account.
    Person(Account),
}

impl Caller {
    /// The account, or why there is none.
    fn account(&self) -> Result<&Account, ApiError> {
        match self {
            Caller::Person(account) => Ok(account),
            Caller::Open => Err(ApiError(StatusCode::NOT_FOUND, "this server has no accounts".into())),
            Caller::New(_) => Err(ApiError(StatusCode::NOT_FOUND, "logged in, but without an account yet".into())),
            Caller::Nobody => Err(unauthorized()),
        }
    }
}

fn unauthorized() -> ApiError {
    ApiError(StatusCode::UNAUTHORIZED, "log in, or send an access token".into())
}

/// What a request carries as an access token: `Authorization: Bearer <token>`, or Basic with the token as password.
fn token(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, rest) = value.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") {
        return Some(rest.trim().to_owned());
    }
    if scheme.eq_ignore_ascii_case("basic") {
        let pair = String::from_utf8(STANDARD.decode(rest.trim()).ok()?).ok()?;
        return pair.split_once(':').map(|(_, password)| password.to_owned());
    }
    None
}

impl Shared {
    fn git(&self) -> Result<&Git, AppError> {
        self.git.as_ref().ok_or(AppError::NoRepositories)
    }

    /// The id a commit has now, if `id` is one from before its repository was converted.
    async fn id_now(&self, repo: &plektaro_core::Repo, id: String) -> Result<String, AppError> {
        match &self.former {
            Some(former) if id.len() == 40 => Ok(former.now(repo, &id).await?.unwrap_or(id)),
            _ => Ok(id),
        }
    }

    /// The one commit whose id begins with `short` – the id it has, or had before its repository was converted. None if
    /// several do.
    async fn called(&self, git: &Git, repo: &plektaro_core::Repo, short: &str) -> Result<Option<String>, AppError> {
        if !plektaro_service::browse::is_short_id(short) {
            return Ok(None);
        }
        let mut commits = git.commits_called(repo, short).await?;
        if let Some(former) = &self.former {
            for id in former.now_called(repo, short).await? {
                // An annotated tag had an id, too: it stands for its commit.
                commits.extend(git.resolve(repo, &id).await?);
            }
        }
        commits.sort();
        commits.dedup();
        Ok(commits.pop().filter(|_| commits.is_empty()))
    }

    /// The commit `reference` names: a branch, a tag, an id or the beginning of one, as [`Shared::called`] has it.
    async fn resolve(
        &self,
        git: &Git,
        repo: &plektaro_core::Repo,
        reference: &str,
    ) -> Result<Option<String>, AppError> {
        let now = self.id_now(repo, reference.to_owned()).await?;
        match git.resolve(repo, &now).await? {
            Some(commit) => Ok(Some(commit)),
            None => self.called(git, repo, reference).await,
        }
    }

    /// Who sent a request – from its access token, or from the session of the web app (with the check against
    /// cross-site requests for anything that changes), or from an access token of the OpenID provider.
    async fn caller(&self, method: &axum::http::Method, headers: &HeaderMap) -> Result<Caller, ApiError> {
        let Some(accounts) = &self.accounts else { return Ok(Caller::Open) };
        let token = token(headers);
        if let Some(token) = token.as_deref().filter(|t| t.starts_with(plektaro_service::TOKEN_PREFIX)) {
            return match accounts.by_token(token).await.map_err(AppError::from)? {
                Some(account) => Ok(Caller::Person(account)),
                None => Err(ApiError(StatusCode::UNAUTHORIZED, "the access token is not valid".into())),
            };
        }
        let Some(login) = &self.login else {
            return match token {
                Some(_) => Err(ApiError(StatusCode::UNAUTHORIZED, "the access token is not valid".into())),
                None => Ok(Caller::Nobody),
            };
        };
        let principal = match login.principal(method, headers).await {
            Ok(principal) => principal,
            // No cookie, a session that ended: no one. A token that is not valid, or a cookie without the check
            // against cross-site requests: refused.
            Err(response) if response.status() == StatusCode::UNAUTHORIZED && token.is_none() => {
                return Ok(Caller::Nobody);
            }
            Err(response) => return Err(ApiError(response.status(), "not allowed".into())),
        };
        let issuer = &login.relying_party().settings().issuer;
        match accounts.by_login(issuer, &principal.subject).await.map_err(AppError::from)? {
            Some(account) => Ok(Caller::Person(account)),
            None => Ok(Caller::New(principal)),
        }
    }

    /// What the caller may do with `repo`; none if they may not even see it, or the server does not have it. On an
    /// open server everyone may do everything.
    async fn permission(&self, caller: &Caller, repo: &plektaro_core::Repo) -> Result<Option<Permission>, AppError> {
        let Some(accounts) = &self.accounts else { return Ok(Some(Permission::Admin)) };
        let who = match caller {
            Caller::Person(account) => Some(account.handle.as_str()),
            _ => None,
        };
        Ok(accounts.permission(who, repo).await?)
    }

    fn accounts(&self) -> Result<&Accounts, ApiError> {
        self.accounts.as_ref().ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "this server has no accounts".into()))
    }
}

/// Every repository the caller may see.
#[utoipa::path(get, path = "/api/v1/repos",
    responses((status = 200, body = Vec<RepoView>), (status = 503, body = Problem)))]
async fn repos(
    State(shared): State<Shared>,
    method: axum::http::Method,
    headers: HeaderMap,
) -> Result<Json<Vec<RepoView>>, ApiError> {
    let Some(accounts) = &shared.accounts else {
        return Ok(Json(shared.git()?.repos()?.into_iter().map(RepoView::from).collect()));
    };
    let caller = shared.caller(&method, &headers).await?;
    let who = caller.account().ok().map(|account| account.handle.as_str());
    let repos = accounts.visible_repos(who).await.map_err(AppError::from)?;
    Ok(Json(repos.into_iter().map(RepoView::from).collect()))
}

/// Makes an empty repository: SHA-256, its first branch `main`. Its owner is the caller, or an organisation they are a
/// member of.
#[utoipa::path(post, path = "/api/v1/repos", request_body = NewRepo,
    responses((status = 201, body = RepoView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 409, body = Problem), (status = 422, body = Problem)))]
async fn create_repo(
    State(shared): State<Shared>,
    method: axum::http::Method,
    headers: HeaderMap,
    Json(new): Json<NewRepo>,
) -> Result<(StatusCode, Json<RepoView>), ApiError> {
    let git = shared.git()?;
    let info = match shared.caller(&method, &headers).await? {
        Caller::Open if new.private => {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "a server without accounts has no private repositories".into(),
            ));
        }
        Caller::Open => {
            let repo = git.create_repo(&new.owner, &new.name).await?;
            RepoInfo { owner: repo.owner, name: repo.name, private: false }
        }
        Caller::Person(account) => {
            shared.accounts()?.create_repo(git, &account.handle, &new.owner, &new.name, new.private).await?
        }
        Caller::Nobody | Caller::New(_) => return Err(unauthorized()),
    };
    Ok((StatusCode::CREATED, Json(RepoView::from(info))))
}

/// What a server offers, for the web app.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ServerView {
    /// Whether it has accounts; if not, everyone may do everything.
    pub accounts: bool,
    /// Where the browser logs in (`/auth/login?next=<path>`), if the server has an OpenID provider.
    pub login: Option<String>,
    /// The server's key (base64url), if it has one: a work that adds it (`key_added` with the handle `work`) gets a
    /// `ref_update` signed by the server for every push.
    pub key: Option<String>,
    /// What is wrong with the server's backups, if its operator has it watch them (`serve --backup-within`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_problem: Option<String>,
}

/// Someone's account, as they see it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UserView {
    /// Who they are here – the owner of their repositories.
    pub handle: String,
    pub name: Option<String>,
}

impl From<&Account> for UserView {
    fn from(account: &Account) -> Self {
        UserView { handle: account.handle.clone(), name: account.name.clone() }
    }
}

/// The account to make for the login of the caller.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewUser {
    /// 1 to 64 of a–z, 0–9, `-`, `_` and `.`, starting with a letter or digit – like the owner of a repository.
    pub handle: String,
}

/// An SSH key of an account.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct KeyView {
    pub id: u64,
    pub title: String,
    /// `<type> <base64>`.
    pub key: String,
    /// `SHA256:…`, as OpenSSH shows it.
    pub fingerprint: String,
    /// When it was added, in milliseconds since 1970.
    pub created: u64,
}

impl From<plektaro_service::SshKey> for KeyView {
    fn from(key: plektaro_service::SshKey) -> Self {
        KeyView { id: key.id, title: key.title, key: key.key, fingerprint: key.fingerprint, created: key.created }
    }
}

/// A new SSH key.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewKey {
    /// 1 to 100 characters.
    pub title: String,
    /// A line of OpenSSH's `.pub` file: `<type> <base64> [comment]`.
    pub key: String,
}

/// An access token of an account; the token itself is shown once, when it is made.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TokenView {
    pub id: u64,
    pub title: String,
    pub created: u64,
    /// The token – only in the answer that makes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl From<plektaro_service::Token> for TokenView {
    fn from(token: plektaro_service::Token) -> Self {
        TokenView { id: token.id, title: token.title, created: token.created, token: None }
    }
}

/// A new access token.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewToken {
    /// What it is for: 1 to 100 characters.
    pub title: String,
}

/// Whether the server runs – for an orchestrator's liveness probe (Kubernetes): it answers whatever its database does.
#[utoipa::path(get, path = "/api/v1/health", responses((status = 204, description = "The server runs.")))]
async fn health() -> StatusCode {
    StatusCode::NO_CONTENT
}

/// Whether the server can serve – for a readiness probe and a load balancer: its database answers.
#[utoipa::path(
    get,
    path = "/api/v1/ready",
    responses(
        (status = 204, description = "The server can serve."),
        (status = 503, description = "Its database does not answer.", body = Problem)
    )
)]
async fn ready(State(shared): State<Shared>) -> Result<StatusCode, ApiError> {
    if let Some(accounts) = &shared.accounts
        && let Err(error) = accounts.database().ping().await
    {
        eprintln!("plektaro: {error}");
        return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, "the server's database does not answer".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Whether the server's backups are recent – for whatever tells its operator. Not part of being ready: a server serves
/// without them.
#[utoipa::path(
    get,
    path = "/api/v1/backup",
    responses(
        (status = 204, description = "They are."),
        (status = 404, description = "The server does not watch them (`serve --backup-within`).", body = Problem),
        (status = 503, description = "The last one, or its copy on another machine, is too old or missing.", body = Problem)
    )
)]
async fn backup(State(shared): State<Shared>) -> Result<StatusCode, ApiError> {
    match shared.workspace.backup_problem() {
        None => Err(ApiError(StatusCode::NOT_FOUND, "this server does not watch its backups".into())),
        Some(None) => Ok(StatusCode::NO_CONTENT),
        Some(Some(problem)) => Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, problem)),
    }
}

/// What this server offers.
#[utoipa::path(get, path = "/api/v1/server", responses((status = 200, body = ServerView)))]
async fn server(State(shared): State<Shared>) -> Json<ServerView> {
    Json(ServerView {
        accounts: shared.accounts.is_some(),
        login: shared.login.as_ref().map(|_| "/auth/login".to_owned()),
        key: shared.workspace.server_device().map(|device| device.public()),
        backup_problem: shared.workspace.backup_problem().flatten(),
    })
}

/// The caller's account.
#[utoipa::path(get, path = "/api/v1/user",
    responses((status = 200, body = UserView), (status = 401, body = Problem),
        (status = 404, body = Problem, description = "logged in without an account, or a server without accounts")))]
async fn user(
    State(shared): State<Shared>,
    method: axum::http::Method,
    headers: HeaderMap,
) -> Result<Json<UserView>, ApiError> {
    Ok(Json(UserView::from(shared.caller(&method, &headers).await?.account()?)))
}

/// Makes the account of the caller's login, with the handle they chose.
#[utoipa::path(post, path = "/api/v1/user", request_body = NewUser,
    responses((status = 201, body = UserView), (status = 401, body = Problem), (status = 409, body = Problem),
        (status = 422, body = Problem)))]
async fn create_user(
    State(shared): State<Shared>,
    method: axum::http::Method,
    headers: HeaderMap,
    Json(new): Json<NewUser>,
) -> Result<(StatusCode, Json<UserView>), ApiError> {
    let principal = match shared.caller(&method, &headers).await? {
        Caller::New(principal) => principal,
        Caller::Person(account) => {
            return Err(ApiError(
                StatusCode::CONFLICT,
                format!("this login has the account {} already", account.handle),
            ));
        }
        Caller::Open => return Err(ApiError(StatusCode::NOT_FOUND, "this server has no accounts".into())),
        Caller::Nobody => return Err(unauthorized()),
    };
    let issuer =
        shared.login.as_ref().expect("a login comes from the provider").relying_party().settings().issuer.clone();
    let login = plektaro_service::Login { issuer, subject: principal.subject };
    let account =
        shared.accounts()?.create(&new.handle, principal.name.as_deref(), Some(login)).await.map_err(AppError::from)?;
    Ok((StatusCode::CREATED, Json(UserView::from(&account))))
}

/// The caller's SSH keys.
#[utoipa::path(get, path = "/api/v1/user/keys", responses((status = 200, body = Vec<KeyView>), (status = 401, body = Problem)))]
async fn keys(
    State(shared): State<Shared>,
    method: axum::http::Method,
    headers: HeaderMap,
) -> Result<Json<Vec<KeyView>>, ApiError> {
    let caller = shared.caller(&method, &headers).await?;
    Ok(Json(caller.account()?.keys.iter().cloned().map(KeyView::from).collect()))
}

/// Adds an SSH key to the caller's account.
#[utoipa::path(post, path = "/api/v1/user/keys", request_body = NewKey,
    responses((status = 201, body = KeyView), (status = 401, body = Problem), (status = 422, body = Problem)))]
async fn add_key(
    State(shared): State<Shared>,
    method: axum::http::Method,
    headers: HeaderMap,
    Json(new): Json<NewKey>,
) -> Result<(StatusCode, Json<KeyView>), ApiError> {
    let caller = shared.caller(&method, &headers).await?;
    let key =
        shared.accounts()?.add_key(&caller.account()?.handle, &new.title, &new.key).await.map_err(AppError::from)?;
    Ok((StatusCode::CREATED, Json(KeyView::from(key))))
}

/// Removes an SSH key of the caller's account.
#[utoipa::path(delete, path = "/api/v1/user/keys/{id}", params(("id" = u64, Path, description = "the key")),
    responses((status = 200, body = KeyView), (status = 401, body = Problem), (status = 404, body = Problem)))]
async fn remove_key(
    State(shared): State<Shared>,
    method: axum::http::Method,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Result<Json<KeyView>, ApiError> {
    let caller = shared.caller(&method, &headers).await?;
    Ok(Json(KeyView::from(shared.accounts()?.remove_key(&caller.account()?.handle, id).await.map_err(AppError::from)?)))
}

/// The caller's access tokens, without the tokens themselves.
#[utoipa::path(get, path = "/api/v1/user/tokens", responses((status = 200, body = Vec<TokenView>), (status = 401, body = Problem)))]
async fn tokens(
    State(shared): State<Shared>,
    method: axum::http::Method,
    headers: HeaderMap,
) -> Result<Json<Vec<TokenView>>, ApiError> {
    let caller = shared.caller(&method, &headers).await?;
    Ok(Json(caller.account()?.tokens.iter().cloned().map(TokenView::from).collect()))
}

/// Makes an access token – for git over HTTP (as the password) and for programs (`Authorization: Bearer`). The answer
/// is the one time the token is shown.
#[utoipa::path(post, path = "/api/v1/user/tokens", request_body = NewToken,
    responses((status = 201, body = TokenView), (status = 401, body = Problem), (status = 422, body = Problem)))]
async fn add_token(
    State(shared): State<Shared>,
    method: axum::http::Method,
    headers: HeaderMap,
    Json(new): Json<NewToken>,
) -> Result<(StatusCode, Json<TokenView>), ApiError> {
    let caller = shared.caller(&method, &headers).await?;
    let (token, secret) =
        shared.accounts()?.add_token(&caller.account()?.handle, &new.title).await.map_err(AppError::from)?;
    Ok((StatusCode::CREATED, Json(TokenView { token: Some(secret), ..TokenView::from(token) })))
}

/// Removes an access token of the caller's account.
#[utoipa::path(delete, path = "/api/v1/user/tokens/{id}", params(("id" = u64, Path, description = "the token")),
    responses((status = 200, body = TokenView), (status = 401, body = Problem), (status = 404, body = Problem)))]
async fn remove_token(
    State(shared): State<Shared>,
    method: axum::http::Method,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Result<Json<TokenView>, ApiError> {
    let caller = shared.caller(&method, &headers).await?;
    Ok(Json(TokenView::from(
        shared.accounts()?.remove_token(&caller.account()?.handle, id).await.map_err(AppError::from)?,
    )))
}

/// The repository's name in a Git path: `notes.git` or `notes`.
fn repo_name(segment: &str) -> &str {
    segment.strip_suffix(".git").unwrap_or(segment)
}

/// What a client sent as `Git-Protocol`, if it is text.
fn git_protocol(headers: &HeaderMap) -> Option<&str> {
    headers.get("git-protocol").and_then(|value| value.to_str().ok())
}

/// A refusal in plain text, which `git` shows to the person.
fn git_refusal(status: StatusCode, text: &str) -> Response {
    (status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], format!("{text}\n")).into_response()
}

/// Asks git for credentials: it asks its credential helper or the person, and sends the token as password.
fn git_unauthorized(text: &str) -> Response {
    let mut response = git_refusal(StatusCode::UNAUTHORIZED, text);
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, header::HeaderValue::from_static("Basic realm=\"plektaro\""));
    response
}

/// Whether the caller may use `service` on the repository – with their account's handle, if they have one – or the
/// refusal git shows.
#[allow(clippy::result_large_err, reason = "the error is the finished answer, built once on the error path")]
async fn git_allowed(
    shared: &Shared,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    service: Service,
) -> Result<Option<String>, Response> {
    if let (Some(jobs), Some(token)) = (&shared.jobs, token(headers).filter(|t| t.starts_with(JOB_TOKEN))) {
        // A running job reads its own repository, and nothing else.
        return match jobs.job_token(&token).await {
            Ok(Some(repo)) if repo.owner == owner && repo.name == repo_name(name) => match service {
                Service::UploadPack => Ok(None),
                Service::ReceivePack => Err(git_refusal(StatusCode::FORBIDDEN, "a job may not push")),
            },
            Ok(_) => Err(git_unauthorized("the job's token is not valid here")),
            Err(error) => Err(git_error(error)),
        };
    }
    let caller = match shared.caller(&axum::http::Method::GET, headers).await {
        Ok(caller) => caller,
        Err(ApiError(StatusCode::UNAUTHORIZED, text)) => return Err(git_unauthorized(&text)),
        Err(ApiError(status, text)) => return Err(git_refusal(status, &text)),
    };
    let Ok(repo) = plektaro_core::Repo::new(owner, repo_name(name)) else {
        return Err(git_refusal(StatusCode::NOT_FOUND, "no such repository"));
    };
    let needed = match service {
        Service::UploadPack => Permission::Read,
        Service::ReceivePack => Permission::Write,
    };
    let has = match shared.permission(&caller, &repo).await {
        Ok(has) => has,
        Err(error) => return Err(git_error(error)),
    };
    match (has, &caller) {
        (Some(has), Caller::Person(account)) if has >= needed => Ok(Some(account.handle.clone())),
        (Some(has), _) if has >= needed => Ok(None),
        // Someone without an account may see more once they log in; a private repository is not there for others.
        (_, Caller::Nobody | Caller::New(_)) => Err(git_unauthorized("log in with an access token as password")),
        (None, _) => Err(git_refusal(StatusCode::NOT_FOUND, "no such repository")),
        (Some(_), _) => {
            Err(git_refusal(StatusCode::FORBIDDEN, &format!("you may not push to {owner}/{}", repo_name(name))))
        }
    }
}

fn git_error(error: AppError) -> Response {
    let ApiError(status, text) = ApiError::from(error);
    // A name that is not valid names no repository.
    let status = if status == StatusCode::UNPROCESSABLE_ENTITY { StatusCode::NOT_FOUND } else { status };
    git_refusal(status, &text)
}

#[derive(Debug, Deserialize)]
struct ServiceQuery {
    service: Option<String>,
}

/// The first request of a client: `GET /<owner>/<name>.git/info/refs?service=git-upload-pack`.
async fn info_refs(
    State(shared): State<Shared>,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ServiceQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(service) = query.service.as_deref().and_then(Service::from_name) else {
        return git_refusal(StatusCode::FORBIDDEN, "only Git's smart HTTP protocol is served");
    };
    if let Err(refusal) = git_allowed(&shared, &headers, &owner, &name, service).await {
        return refusal;
    }
    // A push is refused here: of what is said later git shows the status alone.
    if let (Service::ReceivePack, Ok(git)) = (service, shared.git())
        && let Err(full) = git.room_for(&owner, 0).await
    {
        return git_error(full);
    }
    let advertised = match shared.git() {
        Ok(git) => git.advertise(&owner, repo_name(&name), service, git_protocol(&headers)).await,
        Err(error) => Err(error),
    };
    match advertised {
        Ok(body) => (
            [
                (header::CONTENT_TYPE, format!("application/x-{}-advertisement", service.name())),
                (header::CACHE_CONTROL, "no-cache".to_owned()),
            ],
            body,
        )
            .into_response(),
        Err(error) => git_error(error),
    }
}

/// `POST /<owner>/<name>.git/git-upload-pack`.
async fn upload_pack(state: State<Shared>, path: Path<(String, String)>, headers: HeaderMap, body: Body) -> Response {
    git_rpc(state, path, headers, body, Service::UploadPack).await
}

/// `POST /<owner>/<name>.git/git-receive-pack`.
async fn receive_pack(state: State<Shared>, path: Path<(String, String)>, headers: HeaderMap, body: Body) -> Response {
    git_rpc(state, path, headers, body, Service::ReceivePack).await
}

/// Runs a service on a client's request; the request streams in and the answer streams out.
async fn git_rpc(
    State(shared): State<Shared>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Body,
    service: Service,
) -> Response {
    // Only git sends this type; a web page cannot without asking first (CORS), so no other site can push through a
    // browser on this device.
    let expected = format!("application/x-{}-request", service.name());
    if headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()) != Some(expected.as_str()) {
        return git_refusal(StatusCode::UNSUPPORTED_MEDIA_TYPE, &format!("expected {expected}"));
    }
    let gzip = match headers.get(header::CONTENT_ENCODING).map(|value| value.as_bytes()) {
        None | Some(b"identity") => false,
        Some(b"gzip" | b"x-gzip") => true,
        Some(_) => return git_refusal(StatusCode::UNSUPPORTED_MEDIA_TYPE, "unknown content encoding"),
    };
    let pusher = match git_allowed(&shared, &headers, &owner, &name, service).await {
        Ok(pusher) => pusher,
        Err(refusal) => return refusal,
    };
    let git = match shared.git() {
        Ok(git) => git.clone(),
        Err(error) => return git_error(error),
    };
    let (reader, mut writer) = tokio::io::simplex(64 << 10);
    tokio::spawn(async move {
        // Whoever sends nothing for a while holds a place for `git` for nothing: that is the end then.
        let mut body = plektaro_service::while_sent(body.into_data_stream());
        while let Some(Ok(data)) = body.next().await {
            if writer.write_all(&data).await.is_err() {
                return;
            }
        }
        let _ = writer.shutdown().await;
    });
    match git.serve(&owner, repo_name(&name), service, git_protocol(&headers), pusher.as_deref(), reader, gzip).await {
        Ok(answer) => (
            [
                (header::CONTENT_TYPE, format!("application/x-{}-result", service.name())),
                (header::CACHE_CONTROL, "no-cache".to_owned()),
            ],
            Body::from_stream(ReaderStream::new(answer)),
        )
            .into_response(),
        Err(error) => git_error(error),
    }
}

async fn openapi_json() -> Json<utoipa::openapi::OpenApi> {
    Json(ApiDoc::openapi())
}

/// The web app, built by `pnpm build` into this crate and embedded into the binary; a build without it serves the API
/// alone.
pub static WEB_APP: Folder = kernoid_embed::folder!("web");

/// What the web app may load: itself only – no script, style, font or connection elsewhere, no frames; its own
/// WebAssembly (plektaro-core, which signs in the browser) may be compiled.
const POLICY: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' data:; \
font-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

/// The page shown where the web app is not built into the binary.
const NO_WEB_APP: &str = "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>plektaro</title>\
<body style=\"font-family:system-ui;max-width:40rem;margin:4rem auto;padding:0 1rem\"><h1>plektaro</h1>\
<p>The API runs at <code>/api/v1</code>, described at <code>/api/v1/openapi.json</code>. This build has no web app \
– run <code>pnpm build</code> in <code>web/</code> and build again.</p>";

/// A file of the web app; any other path is the app itself, which routes by the address.
async fn web_app(uri: axum::http::Uri, headers: HeaderMap) -> Response {
    Web::new(&WEB_APP, POLICY).not_built(NO_WEB_APP).answer(uri.path(), &headers)
}

/// The router: the API under `/api/v1`, Git's smart HTTP protocol, the login at `/auth/…`, and the web app around it.
pub fn router(workspace: Workspace, mode: Mode) -> Router {
    router_with(workspace, mode, None)
}

/// The routes of a server with Git LFS (`lfs`), if it has it; its pull requests are kept in the database of its
/// accounts, if it has them.
pub fn router_with(workspace: Workspace, mode: Mode, lfs: Option<plektaro_service::Lfs>) -> Router {
    let pulls = match &mode {
        Mode::Accounts { accounts, .. } => Some(Pulls::new(accounts.database().clone())),
        Mode::Open => None,
    };
    router_full(workspace, mode, lfs, pulls, None, None)
}

/// The routes of a server with Git LFS (`lfs`), pull requests (`pulls`), `jobs` and `releases`, if it has them – an open server
/// too keeps them in a database.
pub fn router_full(
    workspace: Workspace,
    mode: Mode,
    lfs: Option<plektaro_service::Lfs>,
    pulls: Option<Pulls>,
    jobs: Option<Jobs>,
    releases: Option<Releases>,
) -> Router {
    let api = Router::new()
        .route("/openapi.json", get(openapi_json))
        .route("/server", get(server))
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/backup", get(backup))
        .route("/user", get(user).post(create_user))
        .route("/user/keys", get(keys).post(add_key))
        .route("/user/keys/{id}", delete(remove_key))
        .route("/user/tokens", get(tokens).post(add_token))
        .route("/user/tokens/{id}", delete(remove_token))
        .route("/repos", get(repos).post(create_repo))
        .route("/repos/{owner}/{name}", get(access::repo_view).patch(access::change_repo))
        .route("/repos/{owner}/{name}/collaborators", get(access::collaborators))
        .route(
            "/repos/{owner}/{name}/collaborators/{handle}",
            put(access::set_collaborator).delete(access::remove_collaborator),
        )
        .route("/repos/{owner}/{name}/refs", get(browse::refs))
        .route("/repos/{owner}/{name}/contents", get(browse::contents))
        .route("/repos/{owner}/{name}/raw", get(browse::raw))
        .route("/repos/{owner}/{name}/commits", get(browse::commits))
        .route("/repos/{owner}/{name}/commits/{id}", get(browse::commit))
        .route("/repos/{owner}/{name}/former-ids", get(browse::former_ids))
        .route("/repos/{owner}/{name}/compare", get(pulls::compare))
        .route("/repos/{owner}/{name}/pulls", get(pulls::pulls).post(pulls::create_pull))
        .route("/repos/{owner}/{name}/pulls/{number}", get(pulls::pull).patch(pulls::change_pull))
        .route("/repos/{owner}/{name}/pulls/{number}/diff", get(pulls::pull_diff))
        .route("/repos/{owner}/{name}/pulls/{number}/merge", post(pulls::merge_pull))
        .route("/repos/{owner}/{name}/pulls/{number}/comments", post(pulls::comment))
        .route("/repos/{owner}/{name}/pulls/{number}/reviews", post(pulls::review))
        .route("/repos/{owner}/{name}/pulls/{number}/proposal", post(pulls::propose))
        .route("/repos/{owner}/{name}/work", get(pulls::work))
        .route("/repos/{owner}/{name}/work/standing", get(pulls::standing))
        .route("/repos/{owner}/{name}/issues", get(issues::issues).post(issues::create_issue))
        .route("/repos/{owner}/{name}/issues/{number}", get(issues::issue).patch(issues::change_issue))
        .route("/repos/{owner}/{name}/issues/{number}/comments", post(issues::comment_issue))
        .route("/repos/{owner}/{name}/labels", get(issues::labels))
        .route("/repos/{owner}/{name}/labels/{label}", put(issues::set_label).delete(issues::remove_label))
        .route("/repos/{owner}/{name}/deployments", get(deployments::deployments).post(deployments::request_deployment))
        .route("/repos/{owner}/{name}/deployments/{request}/approvals", post(deployments::approve_deployment))
        .route("/repos/{owner}/{name}/deployments/{request}/withdrawals", post(deployments::withdraw_approval))
        .route("/repos/{owner}/{name}/runs", get(jobs::runs).post(jobs::start))
        .route("/repos/{owner}/{name}/startable", get(jobs::startable))
        .route("/repos/{owner}/{name}/runs/{number}", get(jobs::run))
        .route("/repos/{owner}/{name}/runs/{number}/again", post(jobs::again))
        .route("/repos/{owner}/{name}/runs/{number}/cancel", post(jobs::cancel))
        .route("/repos/{owner}/{name}/runs/{number}/jobs/{job}/log", get(jobs::log))
        .route("/repos/{owner}/{name}/runs/{number}/jobs/{job}/results/{result}", get(jobs::result))
        .route("/repos/{owner}/{name}/releases", get(releases::releases).post(releases::create_release))
        .route(
            "/repos/{owner}/{name}/releases/{tag}",
            get(releases::release).patch(releases::change_release).delete(releases::remove_release),
        )
        // Files of any size stream through, checked as they are kept.
        .route(
            "/repos/{owner}/{name}/releases/{tag}/files/{file}",
            get(releases::file).put(releases::put_file).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/repos/{owner}/{name}/secrets", get(jobs::secrets))
        .route(
            "/repos/{owner}/{name}/secrets/{environment}/{secret}",
            put(jobs::set_secret).delete(jobs::remove_secret),
        )
        .route("/owners/{owner}/runners", get(jobs::runners).post(jobs::add_runner_token))
        .route("/owners/{owner}/runners/{id}", delete(jobs::remove_runner_token))
        // The routes of runners (KPR 0018, 4.2).
        .route("/queue/runners/register", post(jobs::register))
        .route("/queue/runners/{id}/claim", post(jobs::ask))
        .route("/queue/jobs/{id}/heartbeat", post(jobs::ask))
        .route("/queue/jobs/{id}/logs", post(jobs::append))
        .route("/queue/jobs/{id}/finish", post(jobs::finish))
        .route("/queue/jobs/{id}/results/{name}", put(jobs::put_result))
        // Not of the protocol: what a job is handed of others' results.
        .route("/queue/inputs/{job}/{name}", get(jobs::input))
        .route("/user/orgs", get(access::user_orgs))
        .route("/orgs", post(access::create_org))
        .route("/orgs/{org}", get(access::org))
        .route("/orgs/{org}/members", get(access::members))
        .route("/orgs/{org}/members/{handle}", put(access::set_member).delete(access::remove_member))
        .route("/orgs/{org}/teams", get(access::teams))
        .route("/orgs/{org}/teams/{team}", get(access::team).put(access::put_team).delete(access::remove_team))
        .route(
            "/orgs/{org}/teams/{team}/members/{handle}",
            put(access::add_team_member).delete(access::remove_team_member),
        )
        .route("/orgs/{org}/teams/{team}/repos/{name}", put(access::add_team_repo).delete(access::remove_team_repo))
        .fallback(|| async { ApiError(StatusCode::NOT_FOUND, "no such route of the API".into()) });
    let git = Router::new()
        .route("/{owner}/{name}/info/refs", get(info_refs))
        .route("/{owner}/{name}/git-upload-pack", post(upload_pack))
        .route("/{owner}/{name}/git-receive-pack", post(receive_pack))
        .route("/{owner}/{name}/archive/{*file}", get(archive::archive))
        .route("/{owner}/{name}/releases/download/{*file}", get(releases::download))
        .route("/{owner}/{name}/info/lfs/objects/batch", post(lfs::batch))
        .route("/{owner}/{name}/info/lfs/locks/verify", post(lfs::verify_locks))
        .route("/{owner}/{name}/info/lfs/objects/{oid}/verify", post(lfs::verify))
        // Objects of any size stream through; Git LFS checks them as they are kept.
        .route(
            "/{owner}/{name}/info/lfs/objects/{oid}",
            get(lfs::download).put(lfs::upload).layer(axum::extract::DefaultBodyLimit::disable()),
        );
    let (accounts, login) = match mode {
        Mode::Open => (None, None),
        Mode::Accounts { accounts, login } => (Some(accounts), login),
    };
    let queue = jobs.as_ref().map(jobs::queue_routes);
    let shared = Shared {
        queue,
        former: pulls.as_ref().map(Pulls::former_ids),
        git: workspace.git().ok(),
        accounts,
        login,
        lfs,
        pulls,
        jobs,
        releases,
        workspace: Arc::new(workspace),
    };
    let logging_in = match shared.login.clone() {
        Some(login) => Login::routes::<Login>().with_state(login),
        None => Router::new(),
    };
    Router::new().nest("/api/v1", api).merge(git).fallback(web_app).with_state(shared).merge(logging_in)
}

/// Serves a workspace at `host` and `port` until interrupted (Ctrl-C, or SIGTERM as an orchestrator sends it) – then
/// takes no new connections and finishes the requests it has; `ready` is told the address. An open server only
/// listens on the device itself. Looks after the `jobs` meanwhile, takes from the provider's `directory` who is active, and
/// holds every address to the `limits`.
#[allow(clippy::too_many_arguments, reason = "each is one part of the server")]
pub async fn serve(
    workspace: Workspace,
    mode: Mode,
    lfs: Option<plektaro_service::Lfs>,
    pulls: Option<Pulls>,
    jobs: Option<Jobs>,
    releases: Option<Releases>,
    directory: Option<Directory>,
    limits: Option<Limits>,
    host: IpAddr,
    port: u16,
    ready: impl FnOnce(SocketAddr),
) -> std::io::Result<()> {
    if matches!(mode, Mode::Open) && !host.is_loopback() {
        return Err(std::io::Error::other("an open server only listens on the device itself (127.0.0.1 or ::1)"));
    }
    let listener = tokio::net::TcpListener::bind(SocketAddr::from((host, port))).await?;
    let address = listener.local_addr()?;
    ready(address);
    if let Some(jobs) = &jobs {
        // Unless it was told where others reach it.
        jobs.set_url(&format!("http://{address}"));
        tokio::spawn(jobs.clone().look_after());
    }
    let stop = {
        let jobs = jobs.clone();
        async move {
            stopped().await;
            // Runners waiting for a job would hold the server up.
            if let Some(jobs) = jobs {
                jobs.stop();
            }
        }
    };
    let mut router = router_full(workspace, mode, lfs, pulls, jobs, releases);
    if let Some(directory) = directory {
        router = router.merge(directory.routes());
    }
    if let Some(limits) = limits {
        router = limits.around(router);
    }
    let service = router.into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, service).with_graceful_shutdown(stop).await
}

/// When the program is asked to stop: Ctrl-C, or SIGTERM where there are signals.
pub async fn stopped() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

mod access;
mod archive;
mod browse;
mod deployments;
mod issues;
mod jobs;
mod lfs;
mod limits;
mod pulls;
mod releases;
mod scim;
pub mod sessions;
#[cfg(test)]
mod tests;
