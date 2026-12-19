// SPDX-License-Identifier: AGPL-3.0-or-later
//! The open API of plektaro: HTTP and JSON under `/api/v1`, described in OpenAPI (`api/openapi.json`), and the web
//! app around it, embedded into the binary. Like every interface, it works through the workspace of `plektaro-service`
//! only. It listens on the device itself; OPEN: authentication and TLS before it listens anywhere else.
//!
//! Git's smart HTTP protocol is served at `/<owner>/<name>.git` (`info/refs`, `git-upload-pack`, `git-receive-pack`);
//! the dumb protocol is not.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post},
};
use http_body_util::BodyExt;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;
use utoipa::{OpenApi, ToSchema};

use plektaro_service::{AppError, Git, Service, Workspace};

/// The description of the API in OpenAPI.
#[derive(Debug, OpenApi)]
#[openapi(
    info(
        title = "plektaro",
        description = "The open API of plektaro – where every work comes together: branches, merges and signed approvals for any kind of work."
    ),
    paths(items, add_item, remove_item, repos, create_repo),
    components(schemas(Problem))
)]
pub struct ApiDoc;

/// The description of the API in OpenAPI, as pretty JSON – what `api/openapi.json` holds.
pub fn openapi() -> String {
    ApiDoc::openapi().to_pretty_json().expect("the description in JSON")
}

/// An item as the API shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ItemView {
    /// Unique within the workspace.
    pub id: u64,
    /// What the item is called.
    pub title: String,
}

impl From<&plektaro_core::Item> for ItemView {
    fn from(item: &plektaro_core::Item) -> Self {
        ItemView { id: item.id, title: item.title.clone() }
    }
}

/// A new item.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewItem {
    /// What it is called: not empty, at most 200 characters.
    pub title: String,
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
}

impl From<plektaro_core::Repo> for RepoView {
    fn from(repo: plektaro_core::Repo) -> Self {
        let path = format!("/{}/{}.git", repo.owner, repo.name);
        RepoView { owner: repo.owner, name: repo.name, path }
    }
}

/// A new repository.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewRepo {
    /// Who it belongs to: 1 to 64 of a–z, 0–9, `-`, `_` and `.`, starting with a letter or digit.
    pub owner: String,
    /// What it is called, by the same rule; not ending in `.git`.
    pub name: String,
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
            AppError::Invalid(_) | AppError::Name(_) | AppError::Id(_) => StatusCode::UNPROCESSABLE_ENTITY,
            AppError::Store(_) | AppError::Git(GitError::NotFound(..)) => StatusCode::NOT_FOUND,
            AppError::Git(GitError::Exists(..)) => StatusCode::CONFLICT,
            AppError::Git(GitError::Invalid(_)) => StatusCode::BAD_REQUEST,
            AppError::NoRepositories => StatusCode::SERVICE_UNAVAILABLE,
            AppError::Git(GitError::Git(_) | GitError::OldGit(_) | GitError::Io(_)) | AppError::Work(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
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

/// The state of the server: one workspace, and its repositories if it has them.
#[derive(Debug, Clone)]
struct Shared {
    workspace: Arc<Mutex<Workspace>>,
    git: Option<Git>,
}

impl Shared {
    fn workspace(&self) -> std::sync::MutexGuard<'_, Workspace> {
        self.workspace.lock().expect("the workspace")
    }

    fn git(&self) -> Result<&Git, AppError> {
        self.git.as_ref().ok_or(AppError::NoRepositories)
    }
}

/// Every item.
#[utoipa::path(get, path = "/api/v1/items", responses((status = 200, body = Vec<ItemView>)))]
async fn items(State(shared): State<Shared>) -> Json<Vec<ItemView>> {
    Json(shared.workspace().items().iter().map(ItemView::from).collect())
}

/// Adds an item.
#[utoipa::path(post, path = "/api/v1/items", request_body = NewItem,
    responses((status = 201, body = ItemView), (status = 422, body = Problem)))]
async fn add_item(
    State(shared): State<Shared>,
    Json(new): Json<NewItem>,
) -> Result<(StatusCode, Json<ItemView>), ApiError> {
    let item = shared.workspace().add_item(&new.title)?;
    Ok((StatusCode::CREATED, Json(ItemView::from(&item))))
}

/// Removes an item.
#[utoipa::path(delete, path = "/api/v1/items/{id}", params(("id" = u64, Path, description = "the item")),
    responses((status = 200, body = ItemView), (status = 404, body = Problem)))]
async fn remove_item(State(shared): State<Shared>, Path(id): Path<u64>) -> Result<Json<ItemView>, ApiError> {
    let item = shared.workspace().remove_item(id)?;
    Ok(Json(ItemView::from(&item)))
}

/// Every repository.
#[utoipa::path(get, path = "/api/v1/repos",
    responses((status = 200, body = Vec<RepoView>), (status = 503, body = Problem)))]
async fn repos(State(shared): State<Shared>) -> Result<Json<Vec<RepoView>>, ApiError> {
    Ok(Json(shared.git()?.repos()?.into_iter().map(RepoView::from).collect()))
}

/// Makes an empty repository: SHA-256, its first branch `main`.
#[utoipa::path(post, path = "/api/v1/repos", request_body = NewRepo,
    responses((status = 201, body = RepoView), (status = 409, body = Problem), (status = 422, body = Problem)))]
async fn create_repo(
    State(shared): State<Shared>,
    Json(new): Json<NewRepo>,
) -> Result<(StatusCode, Json<RepoView>), ApiError> {
    let repo = shared.git()?.create_repo(&new.owner, &new.name).await?;
    Ok((StatusCode::CREATED, Json(RepoView::from(repo))))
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
    let git = match shared.git() {
        Ok(git) => git.clone(),
        Err(error) => return git_error(error),
    };
    let (reader, mut writer) = tokio::io::simplex(64 << 10);
    tokio::spawn(async move {
        let mut body = body;
        while let Some(Ok(frame)) = body.frame().await {
            if let Some(data) = frame.data_ref()
                && writer.write_all(data).await.is_err()
            {
                return;
            }
        }
        let _ = writer.shutdown().await;
    });
    match git.serve(&owner, repo_name(&name), service, git_protocol(&headers), reader, gzip).await {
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

/// The web app, built by `pnpm build` in `web/` and embedded into the binary; a build without it serves the API alone.
#[derive(rust_embed::Embed)]
#[folder = "../../web/dist"]
#[allow_missing = true]
struct WebApp;

/// What the web app may load: itself only – no script, style, font or connection elsewhere, no frames.
const POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
font-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

/// The page shown where the web app is not built into the binary.
const NO_WEB_APP: &str = "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>plektaro</title>\
<body style=\"font-family:system-ui;max-width:40rem;margin:4rem auto;padding:0 1rem\"><h1>plektaro</h1>\
<p>The API runs at <code>/api/v1</code>, described at <code>/api/v1/openapi.json</code>. This build has no web app \
– run <code>pnpm build</code> in <code>web/</code> and build again.</p>";

/// A file of the web app; any other path is the app itself, which routes by the address.
async fn web_app(uri: axum::http::Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let (file, path) = match WebApp::get(path) {
        Some(file) if !path.is_empty() => (file, path),
        _ => match WebApp::get("index.html") {
            Some(file) => (file, "index.html"),
            None => return Html(NO_WEB_APP).into_response(),
        },
    };
    // Built files carry their hash in their name and never change; the page itself is asked for every time.
    let cache = if path.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
    (
        [
            (header::CONTENT_TYPE, file.metadata.mimetype().to_owned()),
            (header::CACHE_CONTROL, cache.to_owned()),
            (header::CONTENT_SECURITY_POLICY, POLICY.to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            (header::REFERRER_POLICY, "no-referrer".to_owned()),
        ],
        file.data,
    )
        .into_response()
}

/// The router: the API under `/api/v1`, Git's smart HTTP protocol, and the web app around it.
pub fn router(workspace: Workspace) -> Router {
    let api = Router::new()
        .route("/openapi.json", get(openapi_json))
        .route("/items", get(items).post(add_item))
        .route("/items/{id}", delete(remove_item))
        .route("/repos", get(repos).post(create_repo))
        .fallback(|| async { ApiError(StatusCode::NOT_FOUND, "no such route of the API".into()) });
    let git = Router::new()
        .route("/{owner}/{name}/info/refs", get(info_refs))
        .route("/{owner}/{name}/git-upload-pack", post(upload_pack))
        .route("/{owner}/{name}/git-receive-pack", post(receive_pack));
    let shared = Shared { git: workspace.git().ok(), workspace: Arc::new(Mutex::new(workspace)) };
    Router::new().nest("/api/v1", api).merge(git).fallback(web_app).with_state(shared)
}

/// Serves a workspace on the device itself, at `port`, until interrupted; `ready` is told the address.
pub async fn serve(workspace: Workspace, port: u16, ready: impl FnOnce(SocketAddr)) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port))).await?;
    ready(listener.local_addr()?);
    axum::serve(listener, router(workspace))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
}

#[cfg(test)]
mod tests;
