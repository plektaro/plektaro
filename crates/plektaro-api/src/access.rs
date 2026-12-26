// SPDX-License-Identifier: AGPL-3.0-or-later
//! Who may do what, through the API: a repository's settings and collaborators, organisations, their members and
//! teams. Only a server with accounts has them.

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use plektaro_service::{AppError, Collaborator, Member, Org, Permission, Role, Team};

use crate::{ApiError, Problem, RepoView, Shared};

/// What someone may do with a repository; each includes the ones before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum PermissionView {
    /// Clone and fetch.
    Read,
    /// Push.
    Write,
    /// Change its settings and who may do what with it.
    Admin,
}

impl From<Permission> for PermissionView {
    fn from(permission: Permission) -> Self {
        match permission {
            Permission::Read => PermissionView::Read,
            Permission::Write => PermissionView::Write,
            Permission::Admin => PermissionView::Admin,
        }
    }
}

impl From<PermissionView> for Permission {
    fn from(permission: PermissionView) -> Self {
        match permission {
            PermissionView::Read => Permission::Read,
            PermissionView::Write => Permission::Write,
            PermissionView::Admin => Permission::Admin,
        }
    }
}

/// Someone's place in an organisation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum RoleView {
    /// Reads every repository of the organisation and makes new ones.
    Member,
    /// Also administers the organisation and all its repositories.
    Owner,
}

impl From<Role> for RoleView {
    fn from(role: Role) -> Self {
        match role {
            Role::Member => RoleView::Member,
            Role::Owner => RoleView::Owner,
        }
    }
}

impl From<RoleView> for Role {
    fn from(role: RoleView) -> Self {
        match role {
            RoleView::Member => Role::Member,
            RoleView::Owner => Role::Owner,
        }
    }
}

/// A change of a repository's settings.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RepoChange {
    /// Whether only those with a permission on it see it.
    pub private: Option<bool>,
}

/// Someone given a permission on a repository.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CollaboratorView {
    pub handle: String,
    pub permission: PermissionView,
}

impl From<Collaborator> for CollaboratorView {
    fn from(c: Collaborator) -> Self {
        CollaboratorView { handle: c.handle, permission: c.permission.into() }
    }
}

/// A permission to give.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Grant {
    pub permission: PermissionView,
}

/// An organisation.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OrgView {
    /// Its handle – the owner of its repositories, from the same namespace as people's.
    pub handle: String,
    pub name: Option<String>,
    /// The caller's role in it, where the answer is about the caller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<RoleView>,
}

impl From<Org> for OrgView {
    fn from(org: Org) -> Self {
        OrgView { handle: org.handle, name: org.name, role: None }
    }
}

/// A new organisation; the caller is its first owner.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewOrg {
    /// 1 to 64 of a–z, 0–9, `-`, `_` and `.`, starting with a letter or digit; not taken by a person either.
    pub handle: String,
    /// The name to show.
    pub name: Option<String>,
}

/// A member of an organisation.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MemberView {
    pub handle: String,
    pub role: RoleView,
}

impl From<Member> for MemberView {
    fn from(member: Member) -> Self {
        MemberView { handle: member.handle, role: member.role.into() }
    }
}

/// A role to give.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Membership {
    pub role: RoleView,
}

/// A team of an organisation.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TeamView {
    pub name: String,
    /// What its members may do with its repositories.
    pub permission: PermissionView,
    /// Whether it has every repository of the organisation, those made later too.
    pub all_repos: bool,
    /// The handles of its members.
    pub members: Vec<String>,
    /// The names of its repositories, if not all.
    pub repos: Vec<String>,
}

impl From<Team> for TeamView {
    fn from(team: Team) -> Self {
        TeamView {
            name: team.name,
            permission: team.permission.into(),
            all_repos: team.all_repos,
            members: team.members,
            repos: team.repos,
        }
    }
}

/// A team's settings.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TeamSettings {
    pub permission: PermissionView,
    /// Every repository of the organisation, those made later too; otherwise those added to it.
    #[serde(default)]
    pub all_repos: bool,
}

/// The repository named in a path – a name that is not valid names none.
fn repo(owner: &str, name: &str) -> Result<plektaro_core::Repo, ApiError> {
    plektaro_core::Repo::new(owner, name).map_err(|_| ApiError(StatusCode::NOT_FOUND, "no such repository".into()))
}

impl Shared {
    /// The caller's handle, if they have an account, and the server's accounts.
    async fn who(
        &self,
        method: &Method,
        headers: &HeaderMap,
    ) -> Result<(Option<String>, &plektaro_service::Accounts), ApiError> {
        let accounts = self.accounts()?;
        let caller = self.caller(method, headers).await?;
        Ok((caller.account().ok().map(|a| a.handle.clone()), accounts))
    }

    /// The handle of the caller's account, which they need, and the server's accounts.
    async fn person(
        &self,
        method: &Method,
        headers: &HeaderMap,
    ) -> Result<(String, &plektaro_service::Accounts), ApiError> {
        let accounts = self.accounts()?;
        let caller = self.caller(method, headers).await?;
        Ok((caller.account()?.handle.clone(), accounts))
    }
}

fn failed(error: impl Into<AppError>) -> ApiError {
    ApiError::from(error.into())
}

/// A repository, with what the caller may do with it.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}",
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 200, body = RepoView), (status = 404, body = Problem)))]
pub(crate) async fn repo_view(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> Result<Json<RepoView>, ApiError> {
    let repo = repo(&owner, &name)?;
    let Some(accounts) = &shared.accounts else {
        if !shared.git()?.repos()?.contains(&repo) {
            return Err(ApiError(StatusCode::NOT_FOUND, format!("no repository {owner}/{name}")));
        }
        return Ok(Json(RepoView { permission: Some(PermissionView::Admin), ..RepoView::from(repo) }));
    };
    let caller = shared.caller(&method, &headers).await?;
    let who = caller.account().ok().map(|a| a.handle.as_str());
    let info = accounts.require(who, &repo, Permission::Read).await.map_err(failed)?;
    let permission = accounts.permission(who, &repo).await.map_err(failed)?;
    Ok(Json(RepoView { permission: permission.map(PermissionView::from), ..RepoView::from(info) }))
}

/// Changes a repository's settings – for its admins.
#[utoipa::path(patch, path = "/api/v1/repos/{owner}/{name}", request_body = RepoChange,
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 200, body = RepoView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem)))]
pub(crate) async fn change_repo(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(change): Json<RepoChange>,
) -> Result<Json<RepoView>, ApiError> {
    let repo = repo(&owner, &name)?;
    let (by, accounts) = shared.person(&method, &headers).await?;
    let mut info = accounts.require(Some(&by), &repo, Permission::Admin).await.map_err(failed)?;
    if let Some(private) = change.private {
        info = accounts.set_private(&by, &repo, private).await.map_err(failed)?;
    }
    Ok(Json(RepoView { permission: Some(PermissionView::Admin), ..RepoView::from(info) }))
}

/// The collaborators of a repository – for its admins.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/collaborators",
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 200, body = Vec<CollaboratorView>), (status = 401, body = Problem),
        (status = 403, body = Problem), (status = 404, body = Problem)))]
pub(crate) async fn collaborators(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> Result<Json<Vec<CollaboratorView>>, ApiError> {
    let repo = repo(&owner, &name)?;
    let (by, accounts) = shared.person(&method, &headers).await?;
    let list = accounts.collaborators(&by, &repo).await.map_err(failed)?;
    Ok(Json(list.into_iter().map(CollaboratorView::from).collect()))
}

/// Gives a person a permission on a repository, or changes it – for its admins.
#[utoipa::path(put, path = "/api/v1/repos/{owner}/{name}/collaborators/{handle}", request_body = Grant,
    params(("owner" = String, Path), ("name" = String, Path), ("handle" = String, Path)),
    responses((status = 200, body = CollaboratorView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn set_collaborator(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, handle)): Path<(String, String, String)>,
    Json(grant): Json<Grant>,
) -> Result<Json<CollaboratorView>, ApiError> {
    let repo = repo(&owner, &name)?;
    let (by, accounts) = shared.person(&method, &headers).await?;
    let c = accounts.set_collaborator(&by, &repo, &handle, grant.permission.into()).await.map_err(failed)?;
    Ok(Json(c.into()))
}

/// Takes a collaborator's permission away – for the repository's admins, and for the collaborator themself.
#[utoipa::path(delete, path = "/api/v1/repos/{owner}/{name}/collaborators/{handle}",
    params(("owner" = String, Path), ("name" = String, Path), ("handle" = String, Path)),
    responses((status = 204), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem)))]
pub(crate) async fn remove_collaborator(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, handle)): Path<(String, String, String)>,
) -> Result<StatusCode, ApiError> {
    let repo = repo(&owner, &name)?;
    let (by, accounts) = shared.person(&method, &headers).await?;
    accounts.remove_collaborator(&by, &repo, &handle).await.map_err(failed)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Makes an organisation; the caller is its first owner.
#[utoipa::path(post, path = "/api/v1/orgs", request_body = NewOrg,
    responses((status = 201, body = OrgView), (status = 401, body = Problem), (status = 409, body = Problem),
        (status = 422, body = Problem)))]
pub(crate) async fn create_org(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Json(new): Json<NewOrg>,
) -> Result<(StatusCode, Json<OrgView>), ApiError> {
    let (by, accounts) = shared.person(&method, &headers).await?;
    let org = accounts.create_org(&by, &new.handle, new.name.as_deref()).await.map_err(failed)?;
    Ok((StatusCode::CREATED, Json(OrgView { role: Some(RoleView::Owner), ..OrgView::from(org) })))
}

/// An organisation.
#[utoipa::path(get, path = "/api/v1/orgs/{org}", params(("org" = String, Path)),
    responses((status = 200, body = OrgView), (status = 404, body = Problem)))]
pub(crate) async fn org(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> Result<Json<OrgView>, ApiError> {
    let (who, accounts) = shared.who(&method, &headers).await?;
    let found = accounts.org(&org).await.map_err(failed)?;
    let role = match who {
        Some(who) => accounts.role(&org, &who).await.map_err(failed)?.map(RoleView::from),
        None => None,
    };
    Ok(Json(OrgView { role, ..OrgView::from(found) }))
}

/// The organisations the caller is a member of, with their role in each.
#[utoipa::path(get, path = "/api/v1/user/orgs",
    responses((status = 200, body = Vec<OrgView>), (status = 401, body = Problem)))]
pub(crate) async fn user_orgs(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Vec<OrgView>>, ApiError> {
    let (by, accounts) = shared.person(&method, &headers).await?;
    let orgs = accounts.orgs_of(&by).await.map_err(failed)?;
    Ok(Json(orgs.into_iter().map(|(org, role)| OrgView { role: Some(role.into()), ..OrgView::from(org) }).collect()))
}

/// The members of an organisation – for its members.
#[utoipa::path(get, path = "/api/v1/orgs/{org}/members", params(("org" = String, Path)),
    responses((status = 200, body = Vec<MemberView>), (status = 404, body = Problem)))]
pub(crate) async fn members(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> Result<Json<Vec<MemberView>>, ApiError> {
    let (who, accounts) = shared.who(&method, &headers).await?;
    let members = accounts.members(who.as_deref(), &org).await.map_err(failed)?;
    Ok(Json(members.into_iter().map(MemberView::from).collect()))
}

/// Makes a person a member of an organisation, or changes their role – for its owners. Its last owner stays one.
#[utoipa::path(put, path = "/api/v1/orgs/{org}/members/{handle}", request_body = Membership,
    params(("org" = String, Path), ("handle" = String, Path)),
    responses((status = 200, body = MemberView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn set_member(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((org, handle)): Path<(String, String)>,
    Json(membership): Json<Membership>,
) -> Result<Json<MemberView>, ApiError> {
    let (by, accounts) = shared.person(&method, &headers).await?;
    let member = accounts.set_member(&by, &org, &handle, membership.role.into()).await.map_err(failed)?;
    Ok(Json(member.into()))
}

/// Takes someone out of an organisation and its teams – for its owners, and for the member themself.
#[utoipa::path(delete, path = "/api/v1/orgs/{org}/members/{handle}",
    params(("org" = String, Path), ("handle" = String, Path)),
    responses((status = 204), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 409, body = Problem)))]
pub(crate) async fn remove_member(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((org, handle)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let (by, accounts) = shared.person(&method, &headers).await?;
    accounts.remove_member(&by, &org, &handle).await.map_err(failed)?;
    Ok(StatusCode::NO_CONTENT)
}

/// The teams of an organisation – for its members.
#[utoipa::path(get, path = "/api/v1/orgs/{org}/teams", params(("org" = String, Path)),
    responses((status = 200, body = Vec<TeamView>), (status = 404, body = Problem)))]
pub(crate) async fn teams(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> Result<Json<Vec<TeamView>>, ApiError> {
    let (who, accounts) = shared.who(&method, &headers).await?;
    let teams = accounts.teams(who.as_deref(), &org).await.map_err(failed)?;
    Ok(Json(teams.into_iter().map(TeamView::from).collect()))
}

/// A team – for the organisation's members.
#[utoipa::path(get, path = "/api/v1/orgs/{org}/teams/{team}", params(("org" = String, Path), ("team" = String, Path)),
    responses((status = 200, body = TeamView), (status = 404, body = Problem)))]
pub(crate) async fn team(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((org, team)): Path<(String, String)>,
) -> Result<Json<TeamView>, ApiError> {
    let (who, accounts) = shared.who(&method, &headers).await?;
    Ok(Json(accounts.team(who.as_deref(), &org, &team).await.map_err(failed)?.into()))
}

/// Makes a team, or changes its settings – for the organisation's owners.
#[utoipa::path(put, path = "/api/v1/orgs/{org}/teams/{team}", request_body = TeamSettings,
    params(("org" = String, Path), ("team" = String, Path)),
    responses((status = 200, body = TeamView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn put_team(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((org, team)): Path<(String, String)>,
    Json(settings): Json<TeamSettings>,
) -> Result<Json<TeamView>, ApiError> {
    let (by, accounts) = shared.person(&method, &headers).await?;
    let team =
        accounts.put_team(&by, &org, &team, settings.permission.into(), settings.all_repos).await.map_err(failed)?;
    Ok(Json(team.into()))
}

/// Removes a team – for the organisation's owners.
#[utoipa::path(delete, path = "/api/v1/orgs/{org}/teams/{team}",
    params(("org" = String, Path), ("team" = String, Path)),
    responses((status = 204), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem)))]
pub(crate) async fn remove_team(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((org, team)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let (by, accounts) = shared.person(&method, &headers).await?;
    accounts.remove_team(&by, &org, &team).await.map_err(failed)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Adds a member of the organisation to a team – for its owners.
#[utoipa::path(put, path = "/api/v1/orgs/{org}/teams/{team}/members/{handle}",
    params(("org" = String, Path), ("team" = String, Path), ("handle" = String, Path)),
    responses((status = 200, body = TeamView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn add_team_member(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((org, team, handle)): Path<(String, String, String)>,
) -> Result<Json<TeamView>, ApiError> {
    let (by, accounts) = shared.person(&method, &headers).await?;
    Ok(Json(accounts.add_team_member(&by, &org, &team, &handle).await.map_err(failed)?.into()))
}

/// Takes someone out of a team – for the organisation's owners.
#[utoipa::path(delete, path = "/api/v1/orgs/{org}/teams/{team}/members/{handle}",
    params(("org" = String, Path), ("team" = String, Path), ("handle" = String, Path)),
    responses((status = 200, body = TeamView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem)))]
pub(crate) async fn remove_team_member(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((org, team, handle)): Path<(String, String, String)>,
) -> Result<Json<TeamView>, ApiError> {
    let (by, accounts) = shared.person(&method, &headers).await?;
    Ok(Json(accounts.remove_team_member(&by, &org, &team, &handle).await.map_err(failed)?.into()))
}

/// Gives a team a repository of the organisation – for its owners.
#[utoipa::path(put, path = "/api/v1/orgs/{org}/teams/{team}/repos/{name}",
    params(("org" = String, Path), ("team" = String, Path), ("name" = String, Path)),
    responses((status = 200, body = TeamView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem)))]
pub(crate) async fn add_team_repo(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((org, team, name)): Path<(String, String, String)>,
) -> Result<Json<TeamView>, ApiError> {
    let (by, accounts) = shared.person(&method, &headers).await?;
    Ok(Json(accounts.add_team_repo(&by, &org, &team, &name).await.map_err(failed)?.into()))
}

/// Takes a repository from a team – for the organisation's owners.
#[utoipa::path(delete, path = "/api/v1/orgs/{org}/teams/{team}/repos/{name}",
    params(("org" = String, Path), ("team" = String, Path), ("name" = String, Path)),
    responses((status = 200, body = TeamView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem)))]
pub(crate) async fn remove_team_repo(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((org, team, name)): Path<(String, String, String)>,
) -> Result<Json<TeamView>, ApiError> {
    let (by, accounts) = shared.person(&method, &headers).await?;
    Ok(Json(accounts.remove_team_repo(&by, &org, &team, &name).await.map_err(failed)?.into()))
}
