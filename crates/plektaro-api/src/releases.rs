// SPDX-License-Identifier: AGPL-3.0-or-later
//! Releases through the API: whoever may read a repository sees and fetches what is published; those who may write make
//! drafts, send their files and publish them; only its admins remove what was published. The files are beside the API
//! too, at `/<owner>/<name>/releases/download/<tag>/<file>`, with git's credentials.

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::Response,
};
use futures_util::TryStreamExt;
use plektaro_core::Repo;
use plektaro_service::{AppError, NewRelease, Permission, Release, ReleaseChange, ReleaseFile, Releases, Service};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::{
    ApiError, Problem, Shared,
    browse::{may, readable},
    git_allowed, git_error, git_refusal,
    jobs::sent,
    repo_name,
};

/// A file of a release.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReleaseFileView {
    /// Its name.
    pub name: String,
    /// Its size in bytes.
    pub size: i64,
    /// The SHA-256 of its bytes, in lower-case hexadecimal.
    pub sha256: String,
}

impl From<ReleaseFile> for ReleaseFileView {
    fn from(ReleaseFile { name, sha256, size }: ReleaseFile) -> Self {
        ReleaseFileView { name, size, sha256 }
    }
}

/// A release.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReleaseView {
    /// The tag it is of.
    pub tag: String,
    /// The commit the tag named when it was published; of a draft, when that was made.
    pub commit: String,
    /// The commit the tag names now; none if it is gone.
    pub tag_commit: Option<String>,
    /// Its title.
    pub title: String,
    /// What is new, and what to do.
    pub notes: String,
    /// Whether it is not meant for everyone yet.
    pub prerelease: bool,
    /// Who made it: a handle, none on an open server.
    pub author: Option<String>,
    /// When it was made, in seconds since 1970.
    pub created: i64,
    /// When it was published, in seconds since 1970; none while it is a draft, which only those who may write see.
    pub published: Option<i64>,
    /// Its files, by name.
    pub files: Vec<ReleaseFileView>,
}

impl From<Release> for ReleaseView {
    fn from(release: Release) -> Self {
        ReleaseView {
            created: release.created / 1000,
            published: release.published.map(|at| at / 1000),
            tag: release.tag,
            commit: release.commit,
            tag_commit: release.tag_commit,
            title: release.title,
            notes: release.notes,
            prerelease: release.prerelease,
            author: release.author,
            files: release.files.into_iter().map(ReleaseFileView::from).collect(),
        }
    }
}

/// A draft to make.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewReleaseBody {
    /// A tag of the repository.
    pub tag: String,
    /// Its title; the tag if not given.
    #[serde(default)]
    pub title: String,
    /// What is new, and what to do.
    #[serde(default)]
    pub notes: String,
    /// Whether it is not meant for everyone yet.
    #[serde(default)]
    pub prerelease: bool,
}

/// What to change about a release.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct ReleaseChangeBody {
    /// A new title.
    #[serde(default)]
    pub title: Option<String>,
    /// New notes.
    #[serde(default)]
    pub notes: Option<String>,
    /// Whether it is not meant for everyone yet.
    #[serde(default)]
    pub prerelease: Option<bool>,
    /// `true` publishes a draft: its files never change from then on.
    #[serde(default)]
    pub publish: bool,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct Skip {
    /// How many of the newest to leave out.
    #[serde(default)]
    skip: i64,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct Expected {
    /// The SHA-256 of the file, in lower-case hexadecimal: nothing else is kept.
    sha256: String,
}

fn kept(shared: &Shared) -> Result<&Releases, ApiError> {
    let none = || ApiError(StatusCode::NOT_FOUND, "this server keeps no releases".into());
    shared.releases.as_ref().ok_or_else(none)
}

/// The repository, and whether the caller is shown its drafts.
async fn visit(
    shared: &Shared,
    method: &Method,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<(Repo, bool), ApiError> {
    let (_, repo) = readable(shared, method, headers, owner, name).await?;
    let caller = shared.caller(method, headers).await?;
    let writes = shared.permission(&caller, &repo).await?.is_some_and(|has| has >= Permission::Write);
    Ok((repo, writes))
}

/// The releases of a repository, newest first, at most 30 at once.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/releases",
    params(("owner" = String, Path), ("name" = String, Path), Skip),
    responses((status = 200, body = Vec<ReleaseView>), (status = 404, body = Problem)))]
pub(crate) async fn releases(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(Skip { skip }): Query<Skip>,
) -> Result<Json<Vec<ReleaseView>>, ApiError> {
    let (repo, writes) = visit(&shared, &method, &headers, &owner, &name).await?;
    let found = kept(&shared)?.list(&repo, writes, skip).await?;
    Ok(Json(found.into_iter().map(ReleaseView::from).collect()))
}

/// Makes a draft of a release of a tag – for those who may write. Send its files, then publish it.
#[utoipa::path(post, path = "/api/v1/repos/{owner}/{name}/releases", request_body = NewReleaseBody,
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 201, body = ReleaseView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn create_release(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(NewReleaseBody { tag, title, notes, prerelease }): Json<NewReleaseBody>,
) -> Result<(StatusCode, Json<ReleaseView>), ApiError> {
    let (repo, who) = may(&shared, &method, &headers, &owner, &name, Permission::Write).await?;
    let new = NewRelease { tag, title, notes, prerelease };
    let made = kept(&shared)?.create(&repo, who.as_deref(), &new).await?;
    Ok((StatusCode::CREATED, Json(made.into())))
}

/// The release of a tag.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/releases/{tag}",
    params(("owner" = String, Path), ("name" = String, Path), ("tag" = String, Path, description = "`/` as `%2F`")),
    responses((status = 200, body = ReleaseView), (status = 404, body = Problem)))]
pub(crate) async fn release(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, tag)): Path<(String, String, String)>,
) -> Result<Json<ReleaseView>, ApiError> {
    let (repo, writes) = visit(&shared, &method, &headers, &owner, &name).await?;
    Ok(Json(kept(&shared)?.get(&repo, &tag, writes).await?.into()))
}

/// Changes what a release says, or publishes a draft – for those who may write.
#[utoipa::path(patch, path = "/api/v1/repos/{owner}/{name}/releases/{tag}", request_body = ReleaseChangeBody,
    params(("owner" = String, Path), ("name" = String, Path), ("tag" = String, Path, description = "`/` as `%2F`")),
    responses((status = 200, body = ReleaseView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn change_release(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, tag)): Path<(String, String, String)>,
    Json(ReleaseChangeBody { title, notes, prerelease, publish }): Json<ReleaseChangeBody>,
) -> Result<Json<ReleaseView>, ApiError> {
    let (repo, _) = may(&shared, &method, &headers, &owner, &name, Permission::Write).await?;
    let change = ReleaseChange { title, notes, prerelease, publish };
    Ok(Json(kept(&shared)?.change(&repo, &tag, &change).await?.into()))
}

/// Removes a release with its files; the tag stays. A draft for those who may write, a published one for the
/// repository's admins.
#[utoipa::path(delete, path = "/api/v1/repos/{owner}/{name}/releases/{tag}",
    params(("owner" = String, Path), ("name" = String, Path), ("tag" = String, Path, description = "`/` as `%2F`")),
    responses((status = 204), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem)))]
pub(crate) async fn remove_release(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, tag)): Path<(String, String, String)>,
) -> Result<StatusCode, ApiError> {
    let (repo, _) = may(&shared, &method, &headers, &owner, &name, Permission::Write).await?;
    let releases = kept(&shared)?;
    let published = releases.get(&repo, &tag, true).await?.published.is_some();
    if published {
        may(&shared, &method, &headers, &owner, &name, Permission::Admin).await?;
    }
    releases.remove(&repo, &tag, published).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Sends a file of a draft, in place of one of the same name – for those who may write. Its length comes in
/// `Content-Length`.
#[utoipa::path(put, path = "/api/v1/repos/{owner}/{name}/releases/{tag}/files/{file}",
    request_body(content = Vec<u8>, content_type = "application/octet-stream"),
    params(("owner" = String, Path), ("name" = String, Path), ("tag" = String, Path, description = "`/` as `%2F`"),
        ("file" = String, Path), Expected),
    responses((status = 200, body = ReleaseFileView), (status = 401, body = Problem), (status = 403, body = Problem),
        (status = 404, body = Problem), (status = 409, body = Problem), (status = 411, body = Problem),
        (status = 413, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn put_file(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, tag, file)): Path<(String, String, String, String)>,
    Query(Expected { sha256 }): Query<Expected>,
    body: Body,
) -> Result<Json<ReleaseFileView>, ApiError> {
    let (repo, _) = may(&shared, &method, &headers, &owner, &name, Permission::Write).await?;
    let size = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    let size = size.ok_or_else(|| ApiError(StatusCode::LENGTH_REQUIRED, "send the file's length".into()))?;
    shared.git()?.room_for(&owner, size).await?;
    let content = body.into_data_stream().map_err(|error| error.to_string());
    Ok(Json(kept(&shared)?.put(&repo, &tag, &file, (&sha256, size), content).await?.into()))
}

/// A file of a release.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/releases/{tag}/files/{file}",
    params(("owner" = String, Path), ("name" = String, Path), ("tag" = String, Path, description = "`/` as `%2F`"),
        ("file" = String, Path)),
    responses((status = 200, body = Vec<u8>, content_type = "application/octet-stream"),
        (status = 404, body = Problem)))]
pub(crate) async fn file(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, tag, file)): Path<(String, String, String, String)>,
) -> Result<Response, ApiError> {
    let (repo, writes) = visit(&shared, &method, &headers, &owner, &name).await?;
    let (file, content) = kept(&shared)?.file(&repo, &tag, &file, writes).await?;
    Ok(sent(&file.name, file.size as u64, content))
}

/// `GET /<owner>/<name>/releases/download/<tag>/<file>`: a file of a published release, for programs.
pub(crate) async fn download(
    State(shared): State<Shared>,
    Path((owner, name, rest)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    if let Err(refusal) = git_allowed(&shared, &headers, &owner, &name, Service::UploadPack).await {
        return refusal;
    }
    // A tag may have `/`, a file's name has none.
    let (Some((tag, file)), Some(releases)) = (rest.rsplit_once('/'), &shared.releases) else {
        return git_refusal(StatusCode::NOT_FOUND, "no such file of a release");
    };
    let found = async {
        let repo = Repo::new(&owner, repo_name(&name))?;
        releases.file(&repo, tag, file, false).await
    };
    match found.await {
        Ok((file, content)) => sent(&file.name, file.size as u64, content),
        Err::<_, AppError>(error) => git_error(error),
    }
}
