// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bringing a repository over from GitHub, with its issues, labels, pull requests, reviews and comments, under the same
//! numbers. It is the operator's to run, on the server's folder and database. Everything is fetched first; then the
//! repository is put into its place and the rest written in one transaction – an import that fails leaves nothing.
//!
//! People there are not accounts here: what they wrote is theirs as `<login>@<host>`, which no handle can be, unless the
//! operator says which account a login is. Nothing imported is signed, so no review counts for a work's rules.
//!
//! A SHA-1 repository becomes a SHA-256 one, unless the operator wants the ids kept; what its commits were called is
//! kept ([`crate::FormerIds`]). Files in Git LFS and those of releases come along into the server's store.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use bytes::Bytes;
use futures_util::Stream;
use kernoid_codec::base64;
use kernoid_http::{Client, Url};
use plektaro_core::Repo;
use plektaro_git::{convert, import::Fetched};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

use crate::{
    AccountError, AppError, BlobError, Blobs, Git, GitError, IssueState, Pointer, PullState, Side, Verdict,
    accounts::now,
    database::{Database, with_pool},
    is_file_name,
};

/// GitHub's API.
pub const GITHUB_API: &str = "https://api.github.com";

/// The most bytes taken of one answer: a page has at most 100 entries of at most 64 KiB of text.
const LARGEST_PAGE: usize = 64 << 20;

/// How many files of Git LFS are asked for at once, as git-lfs does.
const LFS_BATCH: usize = 100;

/// Why an import failed.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    /// What was asked is not valid.
    #[error("{0}")]
    Invalid(String),
    /// GitHub did not answer as expected.
    #[error("GitHub: {0}")]
    Source(String),
    /// The repository or the database here.
    #[error(transparent)]
    App(#[from] AppError),
    /// The database.
    #[error("the database: {0}")]
    Database(#[from] sqlx::Error),
    /// The store of large files here.
    #[error(transparent)]
    Blob(#[from] BlobError),
    /// Someone stopped it.
    #[error("stopped")]
    Stopped,
}

impl From<GitError> for ImportError {
    fn from(error: GitError) -> Self {
        ImportError::App(error.into())
    }
}

/// What to import, and as what.
#[derive(Clone)]
pub struct Import {
    /// The API: [`GITHUB_API`], or `https://<host>/api/v3` of a GitHub Enterprise server.
    pub api: String,
    /// The repository there, `<owner>/<name>`.
    pub source: String,
    /// A token that may read it; without one, only public repositories, and slowly.
    pub token: Option<String>,
    /// The repository here, which must not exist.
    pub into: Repo,
    /// Private or public; as there if not given.
    pub private: Option<bool>,
    /// The accounts here of logins there.
    pub people: BTreeMap<String, String>,
    /// Whether a SHA-1 repository stays one, with the ids it has.
    pub keep_ids: bool,
    /// Where the server keeps files in Git LFS ([`Blobs::open`]).
    pub lfs: Blobs,
    /// Where it keeps the files of releases ([`Blobs::open_releases`]).
    pub release_files: Blobs,
}

impl std::fmt::Debug for Import {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Import").field("source", &self.source).field("into", &self.into).finish_non_exhaustive()
    }
}

/// What an import brought.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Imported {
    /// Issues.
    pub issues: usize,
    /// Pull requests.
    pub pulls: usize,
    /// Comments and reviews.
    pub comments: usize,
    /// Whether only some may see it.
    pub private: bool,
    /// Commits and annotated tags with a new id, as the repository was converted to SHA-256.
    pub renamed: usize,
    /// Releases.
    pub releases: usize,
    /// Files in Git LFS.
    pub lfs: usize,
    /// What could not be brought, a line for each.
    pub left_out: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct User {
    login: String,
}

#[derive(Debug, Deserialize)]
struct SourceRepo {
    full_name: String,
    clone_url: String,
    default_branch: Option<String>,
    private: bool,
}

#[derive(Debug, Deserialize)]
struct SourceLabel {
    name: String,
    color: Option<String>,
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SourceIssue {
    number: i64,
    title: String,
    body: Option<String>,
    user: Option<User>,
    state: String,
    state_reason: Option<String>,
    closed_by: Option<User>,
    #[serde(default)]
    labels: Vec<SourceLabel>,
    created_at: jiff::Timestamp,
    updated_at: jiff::Timestamp,
    /// The list has the pull requests too.
    pull_request: Option<serde::de::IgnoredAny>,
}

#[derive(Debug, Deserialize)]
struct SourceBranch {
    #[serde(rename = "ref")]
    name: String,
    sha: String,
    repo: Option<BranchRepo>,
    label: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BranchRepo {
    full_name: String,
}

#[derive(Debug, Deserialize)]
struct SourcePull {
    number: i64,
    title: String,
    body: Option<String>,
    user: Option<User>,
    state: String,
    merged_at: Option<jiff::Timestamp>,
    merge_commit_sha: Option<String>,
    head: SourceBranch,
    base: SourceBranch,
    created_at: jiff::Timestamp,
    updated_at: jiff::Timestamp,
}

#[derive(Debug, Deserialize)]
struct SourceComment {
    body: Option<String>,
    user: Option<User>,
    created_at: jiff::Timestamp,
    /// Of a comment on an issue or a pull request.
    issue_url: Option<String>,
    /// Of a comment on a line of a pull request.
    pull_request_url: Option<String>,
    path: Option<String>,
    line: Option<i64>,
    original_line: Option<i64>,
    side: Option<String>,
    commit_id: Option<String>,
    original_commit_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SourceReview {
    body: Option<String>,
    user: Option<User>,
    state: String,
    commit_id: Option<String>,
    submitted_at: Option<jiff::Timestamp>,
}

#[derive(Debug, Deserialize)]
struct SourceRelease {
    tag_name: String,
    name: Option<String>,
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    author: Option<User>,
    created_at: jiff::Timestamp,
    published_at: Option<jiff::Timestamp>,
    #[serde(default)]
    assets: Vec<SourceAsset>,
}

#[derive(Debug, Deserialize)]
struct SourceAsset {
    name: String,
    /// Where the API gives it, or sends one on.
    url: String,
    /// Where anyone gets it, if it is public.
    browser_download_url: String,
    size: u64,
    /// `sha256:…`, of newer ones.
    digest: Option<String>,
    /// `uploaded`, unless it never got there whole.
    state: Option<String>,
}

/// An answer of Git LFS's batch API.
#[derive(Debug, Deserialize)]
struct Batch {
    #[serde(default)]
    objects: Vec<BatchObject>,
}

#[derive(Debug, Deserialize)]
struct BatchObject {
    oid: String,
    size: Option<u64>,
    actions: Option<BatchActions>,
}

#[derive(Debug, Deserialize)]
struct BatchActions {
    download: Option<BatchLink>,
}

#[derive(Debug, Deserialize)]
struct BatchLink {
    href: String,
    #[serde(default)]
    header: BTreeMap<String, String>,
}

/// GitHub's REST API, read only.
struct GitHub {
    client: Client,
    /// The same without a limit on how long an answer takes, only on how long it says nothing: for files.
    files: Client,
    api: Url,
    token: Option<String>,
}

impl GitHub {
    fn new(api: &str, token: Option<String>) -> Result<Self, ImportError> {
        let api = Url::parse(&format!("{}/", api.trim_end_matches('/')))
            .map_err(|e| ImportError::Invalid(format!("{api}: {e}")))?;
        secure(&api)?;
        let seconds = std::time::Duration::from_secs;
        let failed = |e: kernoid_http::Error| ImportError::Source(e.to_string());
        // A renamed repository is answered with a redirect, and so is a file; the token does not go to another host.
        let client = || Client::builder().user_agent("plektaro").redirects(5).connect_timeout(seconds(20));
        let files = client().read_timeout(seconds(120)).build().map_err(failed)?;
        let client = client().timeout(seconds(120)).build().map_err(failed)?;
        Ok(GitHub { client, files, api, token })
    }

    /// Whether an address the API names may be asked: one on this machine only if the API is there, too.
    fn secure(&self, url: &Url) -> Result<(), ImportError> {
        secure(url)?;
        match is_here(url) && !is_here(&self.api) {
            true => Err(ImportError::Invalid(format!("{url}: an address of this machine, not of the source"))),
            false => Ok(()),
        }
    }

    /// The answer at `path`, and the address of the next page, if there is one.
    async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<(T, Option<Url>), ImportError> {
        let failed = |e: kernoid_http::Error| ImportError::Source(e.to_string());
        let path = url.path().to_owned();
        let mut request = self
            .client
            .get(url)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28");
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        let answer = answered(self, request.send().await.map_err(failed)?, &path)?;
        let header = |name: &str| answer.headers().get(name).map(str::to_owned);
        let next = header("link").as_deref().and_then(next_page).map(|next| self.api.join(&next));
        let next = next.transpose().map_err(|e| ImportError::Source(format!("the next page: {e}")))?;
        // The token goes nowhere else.
        if next.as_ref().is_some_and(|next| next.origin() != self.api.origin()) {
            return Err(ImportError::Source("the next page is on another host".into()));
        }
        let body = answer.bytes(LARGEST_PAGE).await.map_err(failed)?;
        let found = serde_json::from_slice(&body).map_err(|e| ImportError::Source(format!("{path}: {e}")))?;
        Ok((found, next))
    }

    fn url(&self, path: &str) -> Result<Url, ImportError> {
        self.api.join(path).map_err(|e| ImportError::Invalid(format!("{path}: {e}")))
    }

    async fn one<T: DeserializeOwned>(&self, path: &str) -> Result<T, ImportError> {
        Ok(self.get(self.url(path)?).await?.0)
    }

    async fn all<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>, ImportError> {
        let (mut all, mut next) = (Vec::new(), Some(self.url(path)?));
        let mut seen = BTreeSet::new();
        while let Some(url) = next {
            if !seen.insert(url.to_string()) || seen.len() > PAGES_MAX {
                return Err(ImportError::Source(format!("{path}: its pages do not end")));
            }
            let (page, more): (Vec<T>, _) = self.get(url).await?;
            all.extend(page);
            next = more;
        }
        Ok(all)
    }
}

/// The most pages of a list, with a hundred of something each.
const PAGES_MAX: usize = 100_000;

/// The answer, if it is one with what was asked for; else why not.
fn answered(hub: &GitHub, answer: kernoid_http::Response, what: &str) -> Result<kernoid_http::Response, ImportError> {
    let status = answer.status();
    if status.is_success() {
        return Ok(answer);
    }
    let header = |name: &str| answer.headers().get(name);
    let spent = header("x-ratelimit-remaining") == Some("0");
    let until = header("x-ratelimit-reset").and_then(|at| jiff::Timestamp::from_second(at.parse().ok()?).ok());
    Err(ImportError::Source(match (status.as_u16(), spent, until) {
        (403 | 429, true, Some(until)) if hub.token.is_none() => {
            format!("no more requests without a token until {until}")
        }
        (403 | 429, true, Some(until)) => format!("no more requests until {until}"),
        (404, ..) => format!("{what}: not found – or the token may not see it"),
        _ => format!("{what}: {status}"),
    }))
}

/// The body of an answer, as it comes.
fn body(answer: kernoid_http::Response) -> impl Stream<Item = Result<Bytes, kernoid_http::Error>> + Unpin {
    Box::pin(futures_util::stream::try_unfold(answer, |mut answer| async move {
        Ok(answer.chunk().await?.map(|part| (part, answer)))
    }))
}

/// Fetches a file of a release to `spare`; its SHA-256. It must be as large as `asset` says, and hash to what it says.
async fn fetch_asset(hub: &GitHub, asset: &SourceAsset, spare: &std::path::Path) -> Result<String, ImportError> {
    let wrong = |what: String| ImportError::Source(format!("the file {:?} of a release: {what}", asset.name));
    let failed = |e: kernoid_http::Error| wrong(e.to_string());
    let here = |e: std::io::Error| ImportError::App(GitError::from(e).into());
    let address = |url: &str| Url::parse(url).map_err(|e| wrong(e.to_string()));
    let request = match &hub.token {
        Some(token) => {
            let url = address(&asset.url)?;
            if url.origin() != hub.api.origin() {
                return Err(wrong("its address is on another host".into()));
            }
            hub.files.get(url).header("accept", "application/octet-stream").bearer_auth(token)
        }
        // The API answers few requests an hour without a token, and these do not count.
        None => {
            let url = address(&asset.browser_download_url)?;
            hub.secure(&url)?;
            hub.files.get(url)
        }
    };
    let what = format!("the file {:?} of a release", asset.name);
    let mut answer = answered(hub, request.send().await.map_err(failed)?, &what)?;
    let mut file = tokio::fs::File::create(spare).await.map_err(here)?;
    let (mut hash, mut size) = (Sha256::new(), 0u64);
    while let Some(part) = answer.chunk().await.map_err(failed)? {
        size += part.len() as u64;
        if size > asset.size {
            break;
        }
        hash.update(&part);
        file.write_all(&part).await.map_err(here)?;
    }
    file.flush().await.map_err(here)?;
    if size != asset.size {
        return Err(wrong(format!("not the {} bytes it should have", asset.size)));
    }
    let hash: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    match asset.digest.as_deref().and_then(|digest| digest.strip_prefix("sha256:")) {
        Some(digest) if digest != hash => Err(wrong("it does not have the SHA-256 it should have".into())),
        _ => Ok(hash),
    }
}

/// Keeps the file at `spare` in `store`, and removes it there.
async fn keep(store: &Blobs, hash: &str, size: u64, spare: &std::path::Path) -> Result<(), ImportError> {
    let here = |e: std::io::Error| ImportError::App(GitError::from(e).into());
    let file = tokio::fs::File::open(spare).await.map_err(here)?;
    let parts = futures_util::stream::try_unfold(file, |mut file| async move {
        let mut part = vec![0; 1 << 20];
        let read = file.read(&mut part).await?;
        part.truncate(read);
        Ok::<_, std::io::Error>((read > 0).then(|| (Bytes::from(part), file)))
    });
    store.put_verified(hash, size, Box::pin(parts)).await?;
    tokio::fs::remove_file(spare).await.map_err(here)
}

/// Brings the files in Git LFS that `wanted` stands for into `store`; those that came, or were there.
async fn fetch_lfs(
    hub: &GitHub,
    clone: &Url,
    authorization: Option<&str>,
    wanted: &[Pointer],
    store: &Blobs,
    left_out: &mut Vec<String>,
    tell: &(dyn Fn(String) + Sync),
) -> Result<BTreeSet<Pointer>, ImportError> {
    let failed = |e: kernoid_http::Error| ImportError::Source(format!("Git LFS: {e}"));
    let mut there = BTreeSet::new();
    let address = format!("{}/info/lfs/objects/batch", clone.as_str().trim_end_matches('/'));
    for (index, some) in wanted.chunks(LFS_BATCH).enumerate() {
        tell(format!("{} files in Git LFS, {} done", wanted.len(), index * LFS_BATCH));
        #[derive(Serialize)]
        struct Object<'a> {
            oid: &'a str,
            size: u64,
        }
        let objects: Vec<_> = some.iter().map(|p| Object { oid: &p.oid, size: p.size }).collect();
        let ask = serde_json::json!({"operation": "download", "transfers": ["basic"], "objects": objects});
        let json = "application/vnd.git-lfs+json";
        let mut request = hub.client.post(address.as_str()).body(ask.to_string());
        request = request.header("accept", json).header("content-type", json);
        if let Some(authorization) = authorization {
            request = request.header("authorization", authorization);
        }
        let answer = request.send().await.map_err(failed)?;
        // A repository may hold pointers and have no Git LFS, or none any more: that is no reason to stay there.
        if matches!(answer.status().as_u16(), 403 | 404 | 410 | 422) {
            left_out.push(format!("files in Git LFS: the server does not give them, {}", answer.status()));
            break;
        }
        let answer = answer.error_for_status().map_err(failed)?;
        let batch: Batch = answer.json(LARGEST_PAGE).await.map_err(failed)?;
        for object in batch.objects {
            // One that is missing there has no link, but an error.
            let Some(link) = object.actions.and_then(|actions| actions.download) else { continue };
            // Anyone's pull request may have a pointer with another size: that one is not there.
            let Some(pointer) = some.iter().find(|p| p.oid == object.oid && object.size.is_none_or(|s| s == p.size))
            else {
                continue;
            };
            // Here already, for another repository. That the source gives it is what makes it this one's, too.
            if store.size(&pointer.oid).await? == Some(pointer.size) {
                there.insert(pointer.clone());
                continue;
            }
            let url = Url::parse(&link.href).map_err(|e| ImportError::Source(format!("Git LFS: {e}")))?;
            hub.secure(&url)?;
            let mut request = hub.files.get(url);
            for (name, value) in &link.header {
                request = request.header(name, value);
            }
            let answer = request.send().await.and_then(|answer| answer.error_for_status()).map_err(failed)?;
            match store.put_verified(&pointer.oid, pointer.size, body(answer)).await {
                Ok(()) => _ = there.insert(pointer.clone()),
                // It is said below which did not come.
                Err(BlobError::Mismatch(_)) => {}
                Err(BlobError::TooLarge(max)) => {
                    left_out.push(format!("a file in Git LFS of {} bytes: more than the {max} allowed", pointer.size));
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(there)
}

/// What commits converted before are called now. The same one can have two names, if it was converted twice, with and
/// without its own submodules: then what `owner` has counts, and if that does not tell either, none.
fn new_names(owner: &str, known: &[(String, String, String)]) -> HashMap<[u8; 20], [u8; 32]> {
    let of = |own: bool| {
        let mut names: HashMap<[u8; 20], Option<[u8; 32]>> = HashMap::new();
        for (_, old, new) in known.iter().filter(|(of, ..)| !own || of == owner) {
            let (Some(old), Some(new)) = (convert::id(old.as_bytes()), convert::id(new.as_bytes())) else { continue };
            names.entry(old).and_modify(|name| *name = name.filter(|had| *had == new)).or_insert(Some(new));
        }
        names
    };
    let mut names = of(false);
    names.extend(of(true));
    names.into_iter().filter_map(|(old, new)| Some((old, new?))).collect()
}

/// A release, as it is written: its files are in the store already, below its id.
struct Out {
    id: String,
    of: SourceRelease,
    commit: String,
    /// Names, hashes and sizes.
    files: Vec<(String, String, u64)>,
}

/// Brings the releases whose tags the repository has, with their files. `made` gets the id of each as it is begun.
async fn fetch_releases(
    hub: &GitHub,
    fetched: &Fetched,
    releases: Vec<SourceRelease>,
    store: &Blobs,
    made: &mut Vec<String>,
    left_out: &mut Vec<String>,
) -> Result<Vec<Out>, ImportError> {
    let mut out: Vec<Out> = Vec::new();
    for mut of in releases {
        let tag = of.tag_name.clone();
        let commit = fetched.commit(&format!("refs/tags/{tag}")).await?;
        let Some(commit) = commit.filter(|_| !out.iter().any(|o| o.of.tag_name == tag)) else {
            let draft = if of.draft { "the draft of the release" } else { "the release" };
            left_out.push(format!("{draft} {tag}: it has no tag of its own"));
            continue;
        };
        let id = Uuid::now_v7().to_string();
        made.push(id.clone());
        let part = store.part(&id)?;
        let mut files: Vec<(String, String, u64)> = Vec::new();
        for asset in std::mem::take(&mut of.assets) {
            if !is_file_name(&asset.name) || asset.state.as_deref().is_some_and(|state| state != "uploaded") {
                let why = if is_file_name(&asset.name) { "it is not whole there" } else { "its name is not one here" };
                left_out.push(format!("the file {:?} of the release {tag}: {why}", asset.name));
                continue;
            }
            if let Some(max) = store.max_size().filter(|max| asset.size > *max) {
                left_out
                    .push(format!("the file {:?} of the release {tag}: more than the {max} bytes allowed", asset.name));
                continue;
            }
            let spare = fetched.spare_file();
            let hash = fetch_asset(hub, &asset, &spare).await?;
            keep(&part, &hash, asset.size, &spare).await?;
            files.push((asset.name, hash, asset.size));
        }
        out.push(Out { id, of, commit, files });
    }
    Ok(out)
}

/// Whether the address is this machine's.
fn is_here(url: &Url) -> bool {
    let address = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
    address == "localhost"
        || address.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
}

/// HTTPS, or plain HTTP to this machine.
fn secure(url: &Url) -> Result<(), ImportError> {
    match url.scheme() {
        "https" => Ok(()),
        "http" if is_here(url) => Ok(()),
        _ => Err(ImportError::Invalid(format!("{url}: only https://"))),
    }
}

/// The address of the next page in a `Link` header.
fn next_page(link: &str) -> Option<String> {
    link.split(',').find_map(|part| {
        let (url, about) = part.split_once(';')?;
        about.contains("rel=\"next\"").then(|| url.trim().trim_start_matches('<').trim_end_matches('>').to_owned())
    })
}

/// The number at the end of an address.
fn number_of(url: Option<&str>) -> Option<i64> {
    url?.rsplit('/').next()?.parse().ok()
}

/// A text as the database takes it: PostgreSQL takes no NUL.
fn clean(text: Option<String>) -> String {
    text.unwrap_or_default().replace('\0', "\u{fffd}").replace("\r\n", "\n").trim_end().to_owned()
}

/// A comment on a pull request, as it is written.
struct Said {
    number: i64,
    author: Option<String>,
    body: String,
    place: Option<(String, i64, Side, String)>,
    created: i64,
}

/// Imports a repository; `tell` hears how far it is. If it fails, nothing of it is there – but for files in Git LFS that
/// came already, which no repository has: the next try finds them.
pub async fn import(
    git: &Git,
    database: &Database,
    what: &Import,
    tell: &(dyn Fn(String) + Sync),
    stop: impl Future<Output = ()>,
) -> Result<Imported, ImportError> {
    let mut releases = Vec::new();
    let done = tokio::select! {
        done = bring(git, database, what, tell, &mut releases) => done,
        () = stop => Err(ImportError::Stopped),
    };
    if done.is_err() {
        for id in releases {
            what.release_files.part(&id)?.clear().await?;
        }
    }
    done
}

async fn bring(
    git: &Git,
    database: &Database,
    what: &Import,
    tell: &(dyn Fn(String) + Sync),
    made: &mut Vec<String>,
) -> Result<Imported, ImportError> {
    let into = &what.into;
    let known: Option<i64> = with_pool!(database, pool => {
        sqlx::query_scalar("SELECT created FROM plektaro_repos WHERE owner = $1 AND name = $2")
            .bind(&into.owner).bind(&into.name).fetch_optional(pool).await?
    });
    if known.is_none() {
        git.repositories.remove_unsettled(into)?;
    }
    if known.is_some() || git.repositories.find(into).is_ok() {
        return Err(AppError::from(AccountError::RepoExists(into.owner.clone(), into.name.clone())).into());
    }
    let parts: Vec<&str> = what.source.split('/').collect();
    let plain = |part: &&str| {
        !matches!(*part, "" | "." | "..")
            && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if parts.len() != 2 || !parts.iter().all(plain) {
        return Err(ImportError::Invalid(format!("{:?}: not <owner>/<name>", what.source)));
    }
    let hub = GitHub::new(&what.api, what.token.clone())?;
    let base = format!("repos/{}", what.source);
    let source: SourceRepo = hub.one(&base).await?;
    let clone = Url::parse(&source.clone_url).map_err(|e| ImportError::Source(e.to_string()))?;
    hub.secure(&clone).map_err(|_| ImportError::Source(format!("clones from {clone}, which is not https://")))?;
    let host = clone.host_str().unwrap_or("github.com").to_owned();
    let who = |user: Option<User>| {
        let login = user.map_or("ghost".into(), |u| u.login);
        // Logins are the same in any case.
        let mapped = what.people.iter().find(|(there, _)| there.eq_ignore_ascii_case(&login));
        Some(mapped.map_or_else(|| format!("{login}@{host}"), |(_, here)| here.clone()))
    };

    tell(format!("{}: issues, pull requests and comments", source.full_name));
    let labels: Vec<SourceLabel> = hub.all(&format!("{base}/labels?per_page=100")).await?;
    let mut issues: Vec<SourceIssue> =
        hub.all(&format!("{base}/issues?state=all&sort=created&direction=asc&per_page=100")).await?;
    issues.retain(|issue| issue.pull_request.is_none());
    let pulls: Vec<SourcePull> =
        hub.all(&format!("{base}/pulls?state=all&sort=created&direction=asc&per_page=100")).await?;
    let comments: Vec<SourceComment> =
        hub.all(&format!("{base}/issues/comments?sort=created&direction=asc&per_page=100")).await?;
    let on_lines: Vec<SourceComment> =
        hub.all(&format!("{base}/pulls/comments?sort=created&direction=asc&per_page=100")).await?;
    let mut reviews: Vec<(i64, SourceReview)> = Vec::new();
    for (index, pull) in pulls.iter().enumerate() {
        if index % 100 == 0 {
            tell(format!("reviews of {} pull requests, {index} done", pulls.len()));
        }
        let of: Vec<SourceReview> = hub.all(&format!("{base}/pulls/{}/reviews?per_page=100", pull.number)).await?;
        reviews.extend(of.into_iter().map(|review| (pull.number, review)));
    }

    let releases: Vec<SourceRelease> = hub.all(&format!("{base}/releases?per_page=100")).await?;

    tell(format!("{}: the repository", source.full_name));
    let basic = |token: &String| {
        let pair = format!("x-access-token:{token}");
        format!("Basic {}", base64::STANDARD.encode(pair))
    };
    // The token is for the host of the API and its own repositories: github.com for api.github.com.
    let port = hub.api.port_or_known_default() == clone.port_or_known_default();
    let own = port && hub.api.host_str().is_some_and(|api| api == host || api == format!("api.{host}"));
    let authorization = what.token.as_ref().filter(|_| own).map(basic);
    let mut fetched =
        git.repositories.fetch(clone.as_str(), authorization.as_deref(), source.default_branch.as_deref()).await?;
    let mut left_out = Vec::new();
    let mut ids: HashMap<String, String> = HashMap::new();
    if !what.keep_ids && fetched.is_sha1().await? {
        tell(format!("{}: converting it to SHA-256", source.full_name));
        // Submodules may be repositories that were converted before.
        let known: Vec<(String, String, String)> = with_pool!(database, pool => {
            sqlx::query_as("SELECT owner, former, id FROM plektaro_former_ids").fetch_all(pool).await?
        });
        let has_log = fetched.has_log().await?;
        let converted;
        (fetched, converted) = git.repositories.convert(fetched, new_names(&into.owner, &known)).await?;
        if has_log {
            left_out.push("the log of the work: its records name commits by their old ids".into());
        }
        left_out.extend(converted.old_tags.iter().map(|commit| {
            format!("the new ids in the tag that the merge {commit} carries: what it names is not there")
        }));
        ids = converted.ids.into_iter().collect();
        left_out.extend(converted.submodules.iter().map(|commit| {
            format!(
                "the new id of the submodule's commit {commit}: import the submodule's repository first, if you can"
            )
        }));
    }
    if fetched.has_log().await? {
        tell("the log of a work comes with it: whoever founded that work made its rules, and they hold here".into());
    }
    // What is not known, as no branch has it any more, keeps the name it had.
    let now_called = |id: &String| ids.get(id).unwrap_or(id).clone();
    let named = pulls.iter().flat_map(|p| [Some(&p.head.sha), p.merge_commit_sha.as_ref()]).flatten();
    let there = fetched.commits(named.map(now_called).collect()).await?;

    let wanted = fetched.lfs_pointers().await?;
    let lfs = match wanted.is_empty() {
        true => BTreeSet::new(),
        false => fetch_lfs(&hub, &clone, authorization.as_deref(), &wanted, &what.lfs, &mut left_out, tell).await?,
    };
    let lost = wanted.iter().filter(|pointer| !lfs.contains(pointer));
    left_out.extend(lost.map(|pointer| format!("the file {} in Git LFS: it did not come", pointer.oid)));
    if !releases.is_empty() {
        tell(format!("{} releases with their files", releases.len()));
    }
    let releases = fetch_releases(&hub, &fetched, releases, &what.release_files, made, &mut left_out).await?;

    let mut on_pulls: Vec<Said> = Vec::new();
    let mut on_issues: Vec<Said> = Vec::new();
    let is_pull: HashMap<i64, ()> = pulls.iter().map(|p| (p.number, ())).collect();
    let is_issue: HashMap<i64, ()> = issues.iter().map(|i| (i.number, ())).collect();
    for comment in comments {
        let Some(number) = number_of(comment.issue_url.as_deref()) else { continue };
        let created = comment.created_at.as_millisecond();
        let said = Said { number, author: who(comment.user), body: clean(comment.body), place: None, created };
        if is_pull.contains_key(&number) {
            on_pulls.push(said);
        } else if is_issue.contains_key(&number) {
            on_issues.push(said);
        }
    }
    for comment in on_lines {
        let Some(number) = number_of(comment.pull_request_url.as_deref()).filter(|n| is_pull.contains_key(n)) else {
            continue;
        };
        let side = if comment.side.as_deref() == Some("LEFT") { Side::Old } else { Side::New };
        // The line as it was when it was said: later commits may have moved or removed it.
        let line = comment.original_line.or(comment.line).filter(|line| *line > 0);
        let commit = comment.original_commit_id.or(comment.commit_id);
        let mut body = clean(comment.body);
        let place = match (comment.path, line, commit) {
            (Some(path), Some(line), Some(commit)) => Some((path, line, side, now_called(&commit))),
            (Some(path), ..) => {
                body = format!("{path}: {body}");
                None
            }
            _ => None,
        };
        on_pulls.push(Said {
            number,
            author: who(comment.user),
            body,
            place,
            created: comment.created_at.as_millisecond(),
        });
    }
    on_pulls.sort_by_key(|said| said.created);

    struct Judged {
        number: i64,
        author: Option<String>,
        verdict: Verdict,
        body: String,
        commit: String,
        created: i64,
    }
    let mut judged: Vec<Judged> = Vec::new();
    for (number, review) in reviews {
        let body = clean(review.body);
        let verdict = match review.state.as_str() {
            "APPROVED" => Verdict::Approve,
            "CHANGES_REQUESTED" => Verdict::Changes,
            // One without words only holds comments on lines; a dismissed one holds no more, but what it said stays.
            "COMMENTED" | "DISMISSED" if !body.is_empty() => Verdict::Comment,
            _ => continue,
        };
        let (Some(at), Some(commit)) = (review.submitted_at, review.commit_id) else { continue };
        judged.push(Judged {
            number,
            author: who(review.user),
            verdict,
            body,
            commit: now_called(&commit),
            created: at.as_millisecond(),
        });
    }
    judged.sort_by_key(|review| review.created);

    // An open pull request from another copy brings its branch along, as pull requests here are between branches.
    let mut heads: HashMap<i64, String> = HashMap::new();
    for pull in &pulls {
        let same = pull.head.repo.as_ref().is_some_and(|r| r.full_name.eq_ignore_ascii_case(&source.full_name));
        let head = match (same, pull.state.as_str()) {
            (true, _) => pull.head.name.clone(),
            (false, "open") => {
                let name = format!("github-pull-{}", pull.number);
                match fetched.commit(&format!("refs/pull/{}/head", pull.number)).await? {
                    Some(commit) => fetched.branch(&name, &commit).await?,
                    None => name,
                }
            }
            (false, _) => pull.head.label.clone().unwrap_or_else(|| format!("{host}:{}", pull.head.name)),
        };
        heads.insert(pull.number, head);
    }

    let private = what.private.unwrap_or(source.private);
    let done = Imported {
        issues: issues.len(),
        pulls: pulls.len(),
        comments: on_issues.len() + on_pulls.len() + judged.len(),
        private,
        renamed: ids.len(),
        releases: releases.len(),
        lfs: lfs.len(),
        left_out,
    };
    let next = pulls.iter().map(|p| p.number).chain(issues.iter().map(|i| i.number)).max().unwrap_or(0) + 1;
    // What issues carry may be missing from the list, if a label was made meanwhile.
    let mut looks: BTreeMap<String, (String, String)> = BTreeMap::new();
    for label in issues.iter().flat_map(|i| &i.labels).chain(&labels) {
        let color = label.color.clone().filter(|c| c.len() == 6 && c.bytes().all(|b| b.is_ascii_hexdigit()));
        let color = color.unwrap_or_else(|| "888888".into()).to_ascii_lowercase();
        looks.insert(label.name.clone(), (color, label.description.clone().unwrap_or_default()));
    }
    let commit = |id: Option<&String>| id.map(now_called).filter(|id| there.contains(id));
    let (owner, name) = (&into.owner, &into.name);

    tell(format!("writing {} issues and {} pull requests", issues.len(), pulls.len()));
    with_pool!(database, pool => {
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO plektaro_repos (owner, name, private, created, next_number) VALUES ($1, $2, $3, $4, $5)")
            .bind(owner).bind(name).bind(private).bind(now()).bind(next).execute(&mut *tx).await?;
        for (label, (color, description)) in &looks {
            sqlx::query(
                "INSERT INTO plektaro_labels (owner, name, label, color, description) VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(owner).bind(name).bind(label).bind(color).bind(description).execute(&mut *tx).await?;
        }
        for issue in issues {
            let state = match (issue.state.as_str(), issue.state_reason.as_deref()) {
                ("open", _) => IssueState::Open,
                (_, Some("not_planned" | "duplicate")) => IssueState::Dropped,
                _ => IssueState::Done,
            };
            let closed_by = issue.closed_by.filter(|_| state != IssueState::Open).and_then(|user| who(Some(user)));
            sqlx::query(
                "INSERT INTO plektaro_issues (owner, name, number, title, body, author, state, closed_by, created, updated)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            )
            .bind(owner).bind(name).bind(issue.number).bind(clean(Some(issue.title))).bind(clean(issue.body))
            .bind(who(issue.user)).bind(state.as_str()).bind(closed_by)
            .bind(issue.created_at.as_millisecond()).bind(issue.updated_at.as_millisecond())
            .execute(&mut *tx).await?;
            for label in issue.labels {
                sqlx::query("INSERT INTO plektaro_issue_labels (owner, name, number, label) VALUES ($1, $2, $3, $4)")
                    .bind(owner).bind(name).bind(issue.number).bind(label.name).execute(&mut *tx).await?;
            }
        }
        for said in on_issues {
            sqlx::query(
                "INSERT INTO plektaro_issue_comments (owner, name, number, author, body, created)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(owner).bind(name).bind(said.number).bind(said.author).bind(said.body).bind(said.created)
            .execute(&mut *tx).await?;
        }
        for pull in pulls {
            let state = match (&pull.merged_at, pull.state.as_str()) {
                (Some(_), _) => PullState::Merged,
                (None, "open") => PullState::Open,
                _ => PullState::Closed,
            };
            let over = state != PullState::Open;
            // GitHub names a commit that would merge an open or closed one, too.
            let merge = pull.merge_commit_sha.as_ref().filter(|_| state == PullState::Merged);
            sqlx::query(
                "INSERT INTO plektaro_pulls
                 (owner, name, number, title, body, author, base, head, state, head_commit, merge_commit, created, updated)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
            )
            .bind(owner).bind(name).bind(pull.number).bind(clean(Some(pull.title))).bind(clean(pull.body))
            .bind(who(pull.user)).bind(pull.base.name).bind(heads.get(&pull.number)).bind(state.as_str())
            .bind(over.then(|| commit(Some(&pull.head.sha))).flatten()).bind(commit(merge))
            .bind(pull.created_at.as_millisecond()).bind(pull.updated_at.as_millisecond())
            .execute(&mut *tx).await?;
        }
        for said in on_pulls {
            let (path, line, side, on) = match said.place {
                Some((path, line, side, on)) => (Some(path), Some(line), Some(side.as_str()), Some(on)),
                None => (None, None, None, None),
            };
            sqlx::query(
                "INSERT INTO plektaro_pull_comments
                 (owner, name, number, author, body, path, line, side, commit_id, created)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            )
            .bind(owner).bind(name).bind(said.number).bind(said.author).bind(said.body)
            .bind(path).bind(line).bind(side).bind(on).bind(said.created)
            .execute(&mut *tx).await?;
        }
        for review in judged {
            sqlx::query(
                "INSERT INTO plektaro_pull_reviews (owner, name, number, author, verdict, body, commit_id, created)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(owner).bind(name).bind(review.number).bind(review.author).bind(review.verdict.as_str())
            .bind(review.body).bind(review.commit).bind(review.created)
            .execute(&mut *tx).await?;
        }
        // Many at once: others wait to write as long as this takes.
        for some in ids.iter().collect::<Vec<_>>().chunks(500) {
            let rows: Vec<_> = (0..some.len()).map(|n| format!("($1, $2, ${}, ${})", 2 * n + 3, 2 * n + 4)).collect();
            let sql = format!("INSERT INTO plektaro_former_ids (owner, name, former, id) VALUES {}", rows.join(", "));
            // Made of numbers only.
            let mut insert = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(owner).bind(name);
            for (former, id) in some {
                insert = insert.bind(*former).bind(*id);
            }
            insert.execute(&mut *tx).await?;
        }
        for pointer in &lfs {
            sqlx::query(
                "INSERT INTO plektaro_lfs_objects (owner, name, oid, size, created) VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(owner).bind(name).bind(&pointer.oid).bind(pointer.size as i64).bind(now()).execute(&mut *tx).await?;
        }
        for Out { id, of, commit, files } in releases {
            let title = clean(of.name).replace(char::is_control, " ");
            let title = if title.trim().is_empty() { of.tag_name.clone() } else { title.trim().to_owned() };
            let published = of.published_at.unwrap_or(of.created_at).as_millisecond();
            sqlx::query(
                "INSERT INTO plektaro_releases
                 (id, owner, name, tag, commit_id, title, notes, prerelease, author, created, published)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
            )
            .bind(&id).bind(owner).bind(name).bind(of.tag_name).bind(commit).bind(title).bind(clean(of.body))
            .bind(of.prerelease).bind(who(of.author)).bind(of.created_at.as_millisecond())
            .bind((!of.draft).then_some(published)).execute(&mut *tx).await?;
            for (file, hash, size) in files {
                sqlx::query("INSERT INTO plektaro_release_files (release_id, name, sha256, size) VALUES ($1, $2, $3, $4)")
                    .bind(&id).bind(file).bind(hash).bind(size as i64).execute(&mut *tx).await?;
            }
        }
        // The last thing that may fail but the commit itself: before it, nothing of the import is there. If the commit
        // fails, or this is killed before it, the repository is marked, and no server shows it.
        git.repositories.place(into, fetched)?;
        tx.commit().await?;
    });
    git.repositories.settle(into)?;
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_follow_their_links() {
        let link = r#"<https://api.github.com/x?page=1>; rel="prev", <https://api.github.com/x?page=3>; rel="next""#;
        assert_eq!(next_page(link).as_deref(), Some("https://api.github.com/x?page=3"));
        assert_eq!(next_page(r#"<https://api.github.com/x?page=1>; rel="first""#), None);
        assert_eq!(number_of(Some("https://api.github.com/repos/a/b/issues/12")), Some(12));
        for (url, good) in
            [("https://a.b", true), ("http://127.0.0.1:1", true), ("http://a.b", false), ("file:///", false)]
        {
            assert_eq!(secure(&Url::parse(url).unwrap()).is_ok(), good, "{url}");
        }
        assert_eq!(clean(Some("a\r\nb\0 \n".into())), "a\nb\u{fffd}");
    }

    #[test]
    fn an_api_elsewhere_names_no_address_of_this_machine() {
        for (api, url, good) in [
            ("https://api.example.org", "https://files.example.org/x", true),
            ("https://api.example.org", "http://127.0.0.1:5984/x", false),
            ("https://api.example.org", "https://localhost/x", false),
            ("https://api.example.org", "https://[::1]/x", false),
            ("http://127.0.0.1:1", "http://localhost:2/x", true),
        ] {
            let hub = GitHub::new(api, None).unwrap();
            assert_eq!(hub.secure(&Url::parse(url).unwrap()).is_ok(), good, "{api} {url}");
        }
    }

    #[test]
    fn a_commit_with_two_new_names_is_the_owners_or_none() {
        let known = |owner: &str, old: u8, new: u8| {
            let hex = |byte: u8, count: usize| format!("{byte:02x}").repeat(count);
            (owner.to_owned(), hex(old, 20), hex(new, 32))
        };
        let known = [known("ada", 1, 1), known("lin", 1, 2), known("lin", 2, 3), known("sam", 2, 3)];
        assert_eq!(new_names("ada", &known), HashMap::from([([1; 20], [1; 32]), ([2; 20], [3; 32])]));
        assert_eq!(new_names("kim", &known), HashMap::from([([2; 20], [3; 32])]));
    }
}
