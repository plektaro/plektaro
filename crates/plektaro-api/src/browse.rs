// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reading a repository through the API, for the web app: branches and tags, folders and files, the history and what
//! a commit changed. Everyone who may read the repository may read these.
//!
//! A revision (`ref`) is a branch, a tag or a full commit id – nothing of Git's revision syntax; without one, the
//! default branch. Revisions and paths are query parameters, because both may hold `/`.

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use tokio_util::io::ReaderStream;
use utoipa::{IntoParams, ToSchema};

use plektaro_core::Repo;
use plektaro_service::{Git, Permission, browse};

use crate::{ApiError, Caller, Problem, Shared, unauthorized};

/// The branches and tags of a repository.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RefsView {
    /// The branch a clone checks out, if the repository has any.
    pub default: Option<String>,
    /// Every branch.
    pub branches: Vec<RefView>,
    /// Every tag.
    pub tags: Vec<RefView>,
}

/// A branch or a tag.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RefView {
    /// Its short name.
    pub name: String,
    /// The commit it points at.
    pub commit: String,
}

impl From<browse::Reference> for RefView {
    fn from(reference: browse::Reference) -> Self {
        RefView { name: reference.name, commit: reference.commit }
    }
}

/// What an entry of a folder is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    /// A folder.
    Tree,
    /// A file.
    File,
    /// A file that may be run.
    Executable,
    /// A symbolic link.
    Link,
    /// A commit of another repository.
    Submodule,
}

impl From<browse::Kind> for EntryKind {
    fn from(kind: browse::Kind) -> Self {
        match kind {
            browse::Kind::Tree => EntryKind::Tree,
            browse::Kind::File => EntryKind::File,
            browse::Kind::Executable => EntryKind::Executable,
            browse::Kind::Link => EntryKind::Link,
            browse::Kind::Submodule => EntryKind::Submodule,
        }
    }
}

/// An entry of a folder.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EntryView {
    /// Its name.
    pub name: String,
    /// What it is.
    pub kind: EntryKind,
    /// Its object.
    pub id: String,
    /// Its size in bytes, for files and links.
    pub size: Option<u64>,
}

/// A file kept with Git LFS: in the repository is only a pointer to it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LfsPointer {
    /// Its SHA-256.
    pub oid: String,
    /// Its size in bytes.
    pub size: u64,
}

/// What is at a path of a commit.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ContentView {
    /// A folder.
    Tree {
        /// The commit.
        commit: String,
        /// The folder's path, `""` for the root.
        path: String,
        /// Its entries: folders first, then by name.
        entries: Vec<EntryView>,
    },
    /// A file.
    File {
        /// The commit.
        commit: String,
        /// The file's path.
        path: String,
        /// Its object.
        id: String,
        /// Its size in bytes.
        size: u64,
        /// Its text, if it is text (UTF-8, no NUL) and small enough to show.
        text: Option<String>,
        /// Whether it is binary; neither this nor `text`: too large to show.
        binary: bool,
        /// The file it stands for, if it is a pointer of Git LFS.
        lfs: Option<LfsPointer>,
    },
}

/// Someone named by a commit.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SignatureView {
    /// The name.
    pub name: String,
    /// The address.
    pub email: String,
    /// When, in seconds since 1970 (UTC).
    pub time: i64,
}

impl From<browse::Signature> for SignatureView {
    fn from(signature: browse::Signature) -> Self {
        SignatureView { name: signature.name, email: signature.email, time: signature.time }
    }
}

/// A commit.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CommitView {
    /// Its id.
    pub id: String,
    /// The commits it follows.
    pub parents: Vec<String>,
    /// Who wrote it.
    pub author: SignatureView,
    /// Who committed it.
    pub committer: SignatureView,
    /// The first line of its message.
    pub summary: String,
    /// The rest of its message.
    pub body: String,
}

impl From<browse::Commit> for CommitView {
    fn from(commit: browse::Commit) -> Self {
        CommitView {
            id: commit.id,
            parents: commit.parents,
            author: commit.author.into(),
            committer: commit.committer.into(),
            summary: commit.summary,
            body: commit.body,
        }
    }
}

/// How a file changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeView {
    /// It is new.
    Added,
    /// It is gone.
    Deleted,
    /// Its content or mode changed.
    Modified,
    /// It moved.
    Renamed,
    /// It was copied.
    Copied,
    /// It became another kind of thing.
    TypeChanged,
}

/// What a line of a hunk is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum LineKindView {
    /// In both.
    Context,
    /// Only in the new.
    Added,
    /// Only in the old.
    Deleted,
}

/// A line of a hunk.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LineView {
    /// What it is.
    pub kind: LineKindView,
    /// Its number in the old file.
    pub old: Option<u32>,
    /// Its number in the new file.
    pub new: Option<u32>,
    /// The line.
    pub text: String,
}

/// A part of a file that changed.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HunkView {
    /// `@@ -1,3 +1,4 @@` and its context.
    pub header: String,
    /// Its lines.
    pub lines: Vec<LineView>,
}

/// A file that changed.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FileDiffView {
    /// How.
    pub change: ChangeView,
    /// Its path before.
    pub old_path: Option<String>,
    /// Its path after.
    pub new_path: Option<String>,
    /// Whether it is binary (then without hunks).
    pub binary: bool,
    /// What changed.
    pub hunks: Vec<HunkView>,
}

/// What changed.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiffView {
    /// Every file.
    pub files: Vec<FileDiffView>,
    /// Whether it was too large to show whole and ends early.
    pub truncated: bool,
}

impl From<browse::Diff> for DiffView {
    fn from(diff: browse::Diff) -> Self {
        let files = diff
            .files
            .into_iter()
            .map(|file| FileDiffView {
                change: match file.change {
                    browse::Change::Added => ChangeView::Added,
                    browse::Change::Deleted => ChangeView::Deleted,
                    browse::Change::Modified => ChangeView::Modified,
                    browse::Change::Renamed => ChangeView::Renamed,
                    browse::Change::Copied => ChangeView::Copied,
                    browse::Change::TypeChanged => ChangeView::TypeChanged,
                },
                old_path: file.old_path,
                new_path: file.new_path,
                binary: file.binary,
                hunks: file
                    .hunks
                    .into_iter()
                    .map(|hunk| HunkView {
                        header: hunk.header,
                        lines: hunk
                            .lines
                            .into_iter()
                            .map(|line| LineView {
                                kind: match line.kind {
                                    browse::LineKind::Context => LineKindView::Context,
                                    browse::LineKind::Added => LineKindView::Added,
                                    browse::LineKind::Deleted => LineKindView::Deleted,
                                },
                                old: line.old,
                                new: line.new,
                                text: line.text,
                            })
                            .collect(),
                    })
                    .collect(),
            })
            .collect();
        DiffView { files, truncated: diff.truncated }
    }
}

/// A commit and what it changed against the first commit it follows.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CommitDiffView {
    /// The commit.
    pub commit: CommitView,
    /// What it changed.
    pub diff: DiffView,
    /// Its SHA-1 before the repository was converted to SHA-256. It can be asked for by that, too.
    #[serde(default)]
    pub former: Option<String>,
}

/// Where in a repository.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct At {
    /// A branch, a tag or a full commit id; the default branch if not given.
    #[serde(rename = "ref")]
    #[param(rename = "ref")]
    pub reference: Option<String>,
    /// A path in it; the root if not given.
    pub path: Option<String>,
}

/// A page of a history.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct Page {
    /// A branch, a tag or a full commit id; the default branch if not given.
    #[serde(rename = "ref")]
    #[param(rename = "ref")]
    pub reference: Option<String>,
    /// Only commits that changed this path.
    pub path: Option<String>,
    /// How many of the newest to leave out.
    pub skip: Option<usize>,
    /// How many, at most 100 (the default 30).
    pub limit: Option<usize>,
}

fn not_found(text: impl Into<String>) -> ApiError {
    ApiError(StatusCode::NOT_FOUND, text.into())
}

/// The repository, if the caller may read it – else as if there were none.
pub(crate) async fn readable<'a>(
    shared: &'a Shared,
    method: &Method,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<(&'a Git, Repo), ApiError> {
    let repo = Repo::new(owner, name).map_err(|_| not_found("no such repository"))?;
    let caller = shared.caller(method, headers).await?;
    if shared.permission(&caller, &repo).await?.is_none_or(|p| p < Permission::Read) {
        return Err(not_found(format!("no repository {owner}/{name}")));
    }
    Ok((shared.git()?, repo))
}

/// The repository, if the caller has `needed` on it, and who they are – nobody on an open server.
pub(crate) async fn may(
    shared: &Shared,
    method: &Method,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    needed: Permission,
) -> Result<(Repo, Option<String>), ApiError> {
    let (_, repo) = readable(shared, method, headers, owner, name).await?;
    let caller = shared.caller(method, headers).await?;
    let who = match &caller {
        Caller::Open => None,
        Caller::Person(account) => Some(account.handle.clone()),
        Caller::New(_) | Caller::Nobody => return Err(unauthorized()),
    };
    if shared.permission(&caller, &repo).await?.is_none_or(|has| has < needed) {
        let text = format!("this needs {} on the repository", needed.as_str());
        return Err(ApiError(StatusCode::FORBIDDEN, text));
    }
    Ok((repo, who))
}

/// The commit `reference` names, or the default branch's.
async fn commit_of(shared: &Shared, git: &Git, repo: &Repo, reference: Option<&str>) -> Result<String, ApiError> {
    let reference = match reference {
        Some(reference) => reference.to_owned(),
        None => git.references(repo).await?.default.ok_or_else(|| not_found("the repository is empty"))?,
    };
    shared
        .resolve(git, repo, &reference)
        .await?
        .ok_or_else(|| not_found(format!("no branch, tag or commit {reference}")))
}

/// The branches and tags of a repository.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/refs",
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 200, body = RefsView), (status = 404, body = Problem)))]
pub(crate) async fn refs(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> Result<Json<RefsView>, ApiError> {
    let (git, repo) = readable(&shared, &method, &headers, &owner, &name).await?;
    let references = git.references(&repo).await?;
    Ok(Json(RefsView {
        default: references.default,
        branches: references.branches.into_iter().map(RefView::from).collect(),
        tags: references.tags.into_iter().map(RefView::from).collect(),
    }))
}

/// A folder or a file at a commit.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/contents",
    params(("owner" = String, Path), ("name" = String, Path), At),
    responses((status = 200, body = ContentView), (status = 400, body = Problem), (status = 404, body = Problem)))]
pub(crate) async fn contents(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(at): Query<At>,
) -> Result<Json<ContentView>, ApiError> {
    let (git, repo) = readable(&shared, &method, &headers, &owner, &name).await?;
    let commit = commit_of(&shared, git, &repo, at.reference.as_deref()).await?;
    let path = browse::tree_path(at.path.as_deref().unwrap_or_default()).map_err(plektaro_service::AppError::from)?;
    let content = git.content(&repo, &commit, path).await?.ok_or_else(|| not_found(format!("nothing at {path}")))?;
    let path = path.to_owned();
    Ok(Json(match content {
        browse::Content::Tree(entries) => ContentView::Tree {
            commit,
            path,
            entries: entries
                .into_iter()
                .map(|e| EntryView { name: e.name, kind: e.kind.into(), id: e.id, size: e.size })
                .collect(),
        },
        browse::Content::Blob(blob) => {
            let shown = blob.content.as_deref();
            let binary = shown.is_some_and(|bytes| bytes.contains(&0) || std::str::from_utf8(bytes).is_err());
            let text = shown.filter(|_| !binary).map(|bytes| String::from_utf8_lossy(bytes).into_owned());
            let lfs = text.as_deref().and_then(lfs_pointer);
            ContentView::File { commit, path, id: blob.id, size: blob.size, text, binary, lfs }
        }
    }))
}

/// The file a pointer of Git LFS stands for.
fn lfs_pointer(text: &str) -> Option<LfsPointer> {
    plektaro_service::Pointer::read(text).map(|found| LfsPointer { oid: found.oid, size: found.size })
}

/// A file at a commit as it is, to download. It is never shown as a page of this server: whatever it holds, it comes
/// as `application/octet-stream` in a sandbox.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/raw",
    params(("owner" = String, Path), ("name" = String, Path), At),
    responses((status = 200, description = "The file.", content_type = "application/octet-stream"),
        (status = 404, body = Problem)))]
pub(crate) async fn raw(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(at): Query<At>,
) -> Result<Response, ApiError> {
    let (git, repo) = readable(&shared, &method, &headers, &owner, &name).await?;
    let commit = commit_of(&shared, git, &repo, at.reference.as_deref()).await?;
    let path = at.path.unwrap_or_default();
    let (size, stdout) = git.raw(&repo, &commit, &path).await?.ok_or_else(|| not_found(format!("no file {path}")))?;
    let file = path.rsplit('/').next().unwrap_or("file");
    let file: String =
        file.chars().map(|c| if c.is_ascii_graphic() && c != '"' && c != '\\' { c } else { '_' }).collect();
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CONTENT_LENGTH, size.to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{file}\"")),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            (header::CONTENT_SECURITY_POLICY, "sandbox; default-src 'none'".to_owned()),
        ],
        Body::from_stream(ReaderStream::new(stdout)),
    )
        .into_response())
}

/// A page of the history, newest first.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/commits",
    params(("owner" = String, Path), ("name" = String, Path), Page),
    responses((status = 200, body = Vec<CommitView>), (status = 400, body = Problem), (status = 404, body = Problem)))]
pub(crate) async fn commits(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(page): Query<Page>,
) -> Result<Json<Vec<CommitView>>, ApiError> {
    let (git, repo) = readable(&shared, &method, &headers, &owner, &name).await?;
    let commit = commit_of(&shared, git, &repo, page.reference.as_deref()).await?;
    let path = page.path.unwrap_or_default();
    let limit = page.limit.unwrap_or(30).clamp(1, browse::PAGE_MAX);
    let skip = page.skip.unwrap_or(0).min(1 << 24);
    let commits = git.commits(&repo, &commit, &path, skip, limit).await?;
    Ok(Json(commits.into_iter().map(CommitView::from).collect()))
}

/// A commit and what it changed – against the first commit it follows, or against nothing for a first commit.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/commits/{id}",
    params(("owner" = String, Path), ("name" = String, Path), ("id" = String, Path, description = "the id, or at least 7 digits of its beginning")),
    responses((status = 200, body = CommitDiffView), (status = 400, body = Problem), (status = 404, body = Problem)))]
pub(crate) async fn commit(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, id)): Path<(String, String, String)>,
) -> Result<Json<CommitDiffView>, ApiError> {
    let (git, repo) = readable(&shared, &method, &headers, &owner, &name).await?;
    let id = match browse::is_short_id(&id) {
        // Never a branch of that name.
        true => shared.called(git, &repo, &id).await?.ok_or_else(|| not_found(format!("no commit {id}")))?,
        false => shared.id_now(&repo, id).await?,
    };
    let commit = git.commit(&repo, &id).await?.ok_or_else(|| not_found(format!("no commit {id}")))?;
    let former = match &shared.former {
        Some(former) => former.before(&repo, &commit.id).await?,
        None => None,
    };
    let diff = git.diff(&repo, commit.parents.first().map(String::as_str), &commit.id).await?;
    Ok(Json(CommitDiffView { commit: commit.into(), diff: diff.into(), former }))
}

/// The commits and annotated tags of a repository that was converted to SHA-256 on its import: a line for each, its
/// former id and the one of now. Nothing for any other repository.
#[utoipa::path(get, path = "/api/v1/repos/{owner}/{name}/former-ids",
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 200, body = String, content_type = "text/plain"), (status = 404, body = Problem)))]
pub(crate) async fn former_ids(
    State(shared): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let (_, repo) = readable(&shared, &method, &headers, &owner, &name).await?;
    // In pages, as there may be millions.
    let pages = futures_util::stream::unfold(shared.former.clone().map(|f| (f, String::new())), move |at| {
        let repo = repo.clone();
        async move {
            let (former, after) = at?;
            let page = match former.page(&repo, &after, 10_000).await {
                Ok(page) => page,
                Err(error) => return Some((Err(std::io::Error::other(ApiError::from(error).1)), None)),
            };
            let last = page.last()?.0.clone();
            let lines: String = page.into_iter().map(|(former, id)| format!("{former} {id}\n")).collect();
            Some((Ok(lines), Some((former, last))))
        }
    });
    Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], Body::from_stream(pages)).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointers_of_git_lfs_are_found() {
        let oid = "a".repeat(64);
        let pointer = format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 12345\n");
        let found = lfs_pointer(&pointer).unwrap();
        assert_eq!((found.oid.as_str(), found.size), (oid.as_str(), 12345));
        assert!(lfs_pointer("version 1\n").is_none());
        assert!(lfs_pointer(&pointer.replace(&oid, "xyz")).is_none());
    }
}
