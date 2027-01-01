// SPDX-License-Identifier: AGPL-3.0-or-later
//! The files of a repository at a branch, a tag or a commit, for programs that build from an address instead of a clone:
//! `GET /<owner>/<name>/archive/<ref>.tar.gz`. Who may fetch it is who may fetch the repository, with the same
//! credentials as git.
//!
//! The answer names the address of the same files at their commit, which stays the same when a branch moves on
//! (`Link: <…>; rel="immutable"`): Nix locks to it (its Lockable HTTP Tarball Protocol).

use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use plektaro_core::Repo;
use plektaro_service::{AppError, Git, Service};
use tokio_util::io::ReaderStream;

use crate::{Shared, git_allowed, git_error, git_refusal, lfs::base, repo_name};

/// The commit `reference` names: a branch, a tag or an id, as elsewhere – or `refs/heads/…` and `refs/tags/…`, which
/// tell a branch and a tag of one name apart.
async fn commit(shared: &Shared, git: &Git, repo: &Repo, reference: &str) -> Result<Option<String>, AppError> {
    let full = [("refs/heads/", true), ("refs/tags/", false)];
    let Some((name, branch)) = full.iter().find_map(|(kind, b)| Some((reference.strip_prefix(kind)?, *b))) else {
        return shared.resolve(git, repo, reference).await;
    };
    let refs = git.references(repo).await?;
    let list = if branch { refs.branches } else { refs.tags };
    Ok(list.into_iter().find(|r| r.name == name).map(|r| r.commit))
}

/// `GET /<owner>/<name>/archive/<ref>.tar.gz`.
pub(crate) async fn archive(
    State(shared): State<Shared>,
    Path((owner, name, file)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    if let Err(refusal) = git_allowed(&shared, &headers, &owner, &name, Service::UploadPack).await {
        return refusal;
    }
    let Some(reference) = file.strip_suffix(".tar.gz") else {
        return git_refusal(StatusCode::NOT_FOUND, "an archive is <branch, tag or commit>.tar.gz");
    };
    let name = repo_name(&name);
    let answer = async {
        let git = shared.git()?;
        let repo = Repo::new(&owner, name)?;
        let Some(commit) = commit(&shared, git, &repo, reference).await? else { return Ok(None) };
        let short =
            ["refs/heads/", "refs/tags/"].iter().find_map(|kind| reference.strip_prefix(kind)).unwrap_or(reference);
        let folder = format!("{name}-{}", short.replace('/', "-"));
        let content = git.archive(&repo, &commit, &folder).await?;
        Ok::<_, AppError>(Some((commit, folder, content)))
    };
    let (commit, folder, content) = match answer.await {
        Ok(Some(found)) => found,
        Ok(None) => return git_refusal(StatusCode::NOT_FOUND, &format!("no branch, tag or commit {reference}")),
        Err(error) => return git_error(error),
    };
    let mut response = (
        [
            (header::CONTENT_TYPE, "application/gzip".to_owned()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{folder}.tar.gz\"")),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            (header::CACHE_CONTROL, "no-cache".to_owned()),
        ],
        Body::from_stream(ReaderStream::new(content)),
    )
        .into_response();
    let link = base(&headers).map(|base| format!("<{base}/{owner}/{name}/archive/{commit}.tar.gz>; rel=\"immutable\""));
    if let Some(link) = link.and_then(|link| header::HeaderValue::from_str(&link).ok()) {
        response.headers_mut().insert(header::LINK, link);
    }
    response
}
