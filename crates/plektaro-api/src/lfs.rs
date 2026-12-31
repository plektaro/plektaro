// SPDX-License-Identifier: AGPL-3.0-or-later
//! Git LFS's API for a repository (<https://github.com/git-lfs/git-lfs/blob/main/docs/api/batch.md>): the batch at
//! `/<owner>/<name>.git/info/lfs/objects/batch`, and the objects at `…/info/lfs/objects/<oid>` – pushed through the
//! server, which checks each as it keeps it, and fetched from it – or, with S3, fetched and sent directly with links
//! the server signs, an object sent that way recorded once the client asks to `verify` it. Who may push
//! and fetch is who may push and fetch the repository. Of the locking API only what a push asks: there are no locks.
//! OPEN: locks, transfers that send parts of an object larger than 5 GiB to S3 directly, Git LFS over SSH
//! (`git-lfs-authenticate`).

use std::{collections::BTreeMap, time::Duration};

use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::TryStreamExt;
use plektaro_core::Repo;
use plektaro_service::{BlobError, LfsError, Permission, Service, valid_oid};
use serde::{Deserialize, Serialize};

use crate::{Shared, git_allowed, repo_name};

const MEDIA_TYPE: &str = "application/vnd.git-lfs+json";
/// How long the links of a batch hold.
const LINKS_HOLD: Duration = Duration::from_secs(3600);

#[derive(Debug, Deserialize)]
pub(crate) struct BatchRequest {
    operation: String,
    #[serde(default)]
    transfers: Vec<String>,
    objects: Vec<Pointer>,
    #[serde(default)]
    hash_algo: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Pointer {
    oid: String,
    size: u64,
}

#[derive(Debug, Serialize)]
struct BatchResponse {
    transfer: &'static str,
    objects: Vec<ObjectAnswer>,
    hash_algo: &'static str,
}

#[derive(Debug, Serialize)]
struct ObjectAnswer {
    oid: String,
    size: u64,
    authenticated: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    actions: BTreeMap<&'static str, Action>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<ObjectError>,
}

#[derive(Debug, Serialize)]
struct Action {
    href: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    header: BTreeMap<String, String>,
    expires_in: u64,
}

#[derive(Debug, Serialize)]
struct ObjectError {
    code: u16,
    message: String,
}

/// An answer of Git LFS's API that is not a batch: `{"message": …}`.
fn refusal(status: StatusCode, message: &str) -> Response {
    (status, [(header::CONTENT_TYPE, MEDIA_TYPE)], Json(serde_json::json!({ "message": message }))).into_response()
}

/// Git's refusal (plain text) as Git LFS's (JSON), keeping its status and headers – a request for credentials too.
async fn as_lfs(response: Response) -> Response {
    let (mut parts, body) = response.into_parts();
    let text = axum::body::to_bytes(body, 4096).await.unwrap_or_default();
    let message = String::from_utf8_lossy(&text).trim().to_owned();
    parts.headers.insert(header::CONTENT_TYPE, header::HeaderValue::from_static(MEDIA_TYPE));
    Response::from_parts(parts, Body::from(serde_json::json!({ "message": message }).to_string()))
}

/// The repository, if the caller may do `access` with it and the server has it and Git LFS.
#[allow(clippy::result_large_err, reason = "the refusal is the response, sent once")]
async fn allowed(
    shared: &Shared,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    access: Permission,
) -> Result<(Repo, plektaro_service::Lfs), Response> {
    let service = match access {
        Permission::Read => Service::UploadPack,
        Permission::Write | Permission::Admin => Service::ReceivePack,
    };
    if let Err(refusal) = git_allowed(shared, headers, owner, name, service).await {
        return Err(as_lfs(refusal).await);
    }
    let Some(lfs) = shared.lfs.clone() else {
        return Err(refusal(StatusCode::NOT_FOUND, "this server has no Git LFS"));
    };
    let repo = Repo::new(owner, repo_name(name)).map_err(|_| refusal(StatusCode::NOT_FOUND, "no such repository"))?;
    let exists = match shared.git() {
        Ok(git) => git.repos().map(|repos| repos.contains(&repo)).unwrap_or(false),
        Err(_) => false,
    };
    if !exists {
        return Err(refusal(StatusCode::NOT_FOUND, "no such repository"));
    }
    Ok((repo, lfs))
}

/// Refuses `size` more bytes if the repository's owner may not have them.
#[allow(clippy::result_large_err, reason = "the refusal is the response, sent once")]
async fn room_for(shared: &Shared, repo: &Repo, size: u64) -> Result<(), Response> {
    let checked = match shared.git() {
        Ok(git) => git.room_for(&repo.owner, size).await,
        Err(error) => Err(error),
    };
    match checked {
        Ok(()) => Ok(()),
        Err(error) => Err(as_lfs(crate::git_error(error)).await),
    }
}

/// Where the client reached this server: its host, and the scheme a proxy in front of it names.
pub(crate) fn base(headers: &HeaderMap) -> Option<String> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let scheme = match headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) {
        Some("https") => "https",
        _ => "http",
    };
    Some(format!("{scheme}://{host}"))
}

/// `POST /<owner>/<name>.git/info/lfs/objects/batch`.
pub(crate) async fn batch(
    State(shared): State<Shared>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    // Only Git LFS sends this type; a web page cannot without asking first (CORS).
    let media = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
    if !media.starts_with(MEDIA_TYPE) {
        return refusal(StatusCode::UNSUPPORTED_MEDIA_TYPE, &format!("expected {MEDIA_TYPE}"));
    }
    let request: BatchRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(error) => return refusal(StatusCode::UNPROCESSABLE_ENTITY, &format!("not a batch: {error}")),
    };
    if !request.transfers.is_empty() && !request.transfers.iter().any(|t| t == "basic") {
        return refusal(StatusCode::UNPROCESSABLE_ENTITY, "only the basic transfer");
    }
    if request.hash_algo.as_deref().is_some_and(|algo| algo != "sha256") {
        return refusal(StatusCode::CONFLICT, "only sha256");
    }
    let access = match request.operation.as_str() {
        "download" => Permission::Read,
        "upload" => Permission::Write,
        _ => return refusal(StatusCode::UNPROCESSABLE_ENTITY, "the operation is download or upload"),
    };
    let (repo, lfs) = match allowed(&shared, &headers, &owner, &name, access).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let Some(base) = base(&headers) else { return refusal(StatusCode::BAD_REQUEST, "no Host") };
    let object_url = |oid: &str| format!("{base}/{owner}/{}.git/info/lfs/objects/{oid}", repo.name);
    // The links to this server carry the credentials the batch came with.
    let mut credentials = BTreeMap::new();
    if let Some(value) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        credentials.insert("Authorization".to_owned(), value.to_owned());
    }
    let mut objects = Vec::with_capacity(request.objects.len());
    // What is left for the owner when all before were sent.
    let mut room = match shared.git() {
        Ok(git) if access != Permission::Read => match git.room(&repo.owner).await {
            Ok(room) => room,
            Err(error) => return as_lfs(crate::git_error(error)).await,
        },
        _ => None,
    };
    for Pointer { oid, size } in request.objects {
        let mut answer =
            ObjectAnswer { oid: oid.clone(), size, authenticated: true, actions: BTreeMap::new(), error: None };
        let fail = |code: u16, message: String| Some(ObjectError { code, message });
        if !valid_oid(&oid) {
            answer.error = fail(422, "not a SHA-256".into());
            objects.push(answer);
            continue;
        }
        let held = match lfs.size(&repo, &oid).await {
            Ok(held) => held,
            Err(error) => {
                eprintln!("plektaro: {error}");
                answer.error = fail(500, "the server's database failed".into());
                objects.push(answer);
                continue;
            }
        };
        match (access, held) {
            (Permission::Read, None) => answer.error = fail(404, "no such object in this repository".into()),
            (Permission::Read, Some(held)) if held != size => answer.error = fail(422, format!("its size is {held}")),
            (Permission::Read, Some(_)) => {
                let action = match lfs.blobs().download_url(&oid, LINKS_HOLD) {
                    // From S3 directly.
                    Ok(Some(href)) => Action { href, header: BTreeMap::new(), expires_in: LINKS_HOLD.as_secs() },
                    Ok(None) => {
                        Action { href: object_url(&oid), header: credentials.clone(), expires_in: LINKS_HOLD.as_secs() }
                    }
                    Err(error) => {
                        eprintln!("plektaro: {error}");
                        answer.error = fail(500, "the store of large files failed".into());
                        objects.push(answer);
                        continue;
                    }
                };
                answer.actions.insert("download", action);
            }
            // The repository has it already: nothing to send.
            (Permission::Write | Permission::Admin, Some(_)) => {}
            (Permission::Write | Permission::Admin, None) => {
                if let Some(max) = lfs.blobs().max_size()
                    && size > max
                {
                    answer.error = fail(413, format!("this server takes objects of up to {max} bytes"));
                    objects.push(answer);
                    continue;
                }
                if let Some(left) = &mut room {
                    if size > *left {
                        answer.error = fail(507, format!("{} has no room left on this server", repo.owner));
                        objects.push(answer);
                        continue;
                    }
                    *left -= size;
                }
                let through_server =
                    Action { href: object_url(&oid), header: credentials.clone(), expires_in: LINKS_HOLD.as_secs() };
                // One that is in the store for another repository comes through the server: only so it proves that whoever
                // sends it has it.
                let link = match lfs.blobs().size(&oid).await {
                    Ok(None) => lfs.blobs().upload_url(&oid, size, LINKS_HOLD),
                    Ok(Some(_)) => Ok(None),
                    Err(error) => Err(error),
                };
                match link {
                    // To S3 directly; then the client asks the server to verify it, which records it.
                    Ok(Some(link)) => {
                        let header = link.headers.into_iter().collect();
                        answer
                            .actions
                            .insert("upload", Action { href: link.url, header, expires_in: LINKS_HOLD.as_secs() });
                        let verify = Action {
                            href: format!("{}/verify", object_url(&oid)),
                            header: credentials.clone(),
                            expires_in: LINKS_HOLD.as_secs(),
                        };
                        answer.actions.insert("verify", verify);
                    }
                    Ok(None) => {
                        answer.actions.insert("upload", through_server);
                    }
                    Err(error) => {
                        eprintln!("plektaro: {error}");
                        answer.error = fail(500, "the store of large files failed".into());
                    }
                }
            }
        }
        objects.push(answer);
    }
    let response = BatchResponse { transfer: "basic", objects, hash_algo: "sha256" };
    ([(header::CONTENT_TYPE, MEDIA_TYPE)], Json(response)).into_response()
}

/// `PUT /<owner>/<name>.git/info/lfs/objects/<oid>`: an object, checked as it is kept.
pub(crate) async fn upload(
    State(shared): State<Shared>,
    Path((owner, name, oid)): Path<(String, String, String)>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let (repo, lfs) = match allowed(&shared, &headers, &owner, &name, Permission::Write).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let Some(size) = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse::<u64>().ok()) else {
        return refusal(StatusCode::LENGTH_REQUIRED, "send the object's length");
    };
    if let Err(full) = room_for(&shared, &repo, size).await {
        return full;
    }
    let stream = body.into_data_stream().map_err(|error| error.to_string());
    match lfs.put(&repo, &oid, size, stream).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(LfsError::Blob(BlobError::Id(_) | BlobError::Mismatch(_)) | LfsError::Blob(BlobError::NotFound)) => {
            refusal(StatusCode::UNPROCESSABLE_ENTITY, "the object is not what it claims to be")
        }
        Err(LfsError::Blob(BlobError::TooLarge(max))) => {
            refusal(StatusCode::PAYLOAD_TOO_LARGE, &format!("this server takes objects of up to {max} bytes"))
        }
        Err(error) => {
            eprintln!("plektaro: {error}");
            refusal(StatusCode::INTERNAL_SERVER_ERROR, "the store of large files failed")
        }
    }
}

/// `POST /<owner>/<name>.git/info/lfs/objects/<oid>/verify`, which Git LFS sends after it sent an object to S3
/// directly: records the object as the repository's if the store has it, as large as announced.
pub(crate) async fn verify(
    State(shared): State<Shared>,
    Path((owner, name, oid)): Path<(String, String, String)>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    // As the batch: only Git LFS sends this type.
    let media = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
    if !media.starts_with(MEDIA_TYPE) {
        return refusal(StatusCode::UNSUPPORTED_MEDIA_TYPE, &format!("expected {MEDIA_TYPE}"));
    }
    let (repo, lfs) = match allowed(&shared, &headers, &owner, &name, Permission::Write).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let pointer: Pointer = match serde_json::from_slice(&body) {
        Ok(pointer) => pointer,
        Err(error) => return refusal(StatusCode::UNPROCESSABLE_ENTITY, &format!("not an object: {error}")),
    };
    if pointer.oid != oid {
        return refusal(StatusCode::UNPROCESSABLE_ENTITY, "the object differs from the one in the path");
    }
    if let Err(full) = room_for(&shared, &repo, pointer.size).await {
        return full;
    }
    match lfs.verify(&repo, &oid, pointer.size).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(LfsError::Blob(BlobError::NotFound)) => refusal(StatusCode::NOT_FOUND, "the store has no such object"),
        Err(LfsError::Blob(BlobError::Id(_) | BlobError::Mismatch(_))) => {
            refusal(StatusCode::UNPROCESSABLE_ENTITY, "the object is not what it claims to be")
        }
        Err(error) => {
            eprintln!("plektaro: {error}");
            refusal(StatusCode::INTERNAL_SERVER_ERROR, "the store of large files failed")
        }
    }
}

/// `GET /<owner>/<name>.git/info/lfs/objects/<oid>`: an object of the repository.
pub(crate) async fn download(
    State(shared): State<Shared>,
    Path((owner, name, oid)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let (repo, lfs) = match allowed(&shared, &headers, &owner, &name, Permission::Read).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    match lfs.size(&repo, &oid).await {
        Ok(Some(_)) => {}
        Ok(None) => return refusal(StatusCode::NOT_FOUND, "no such object in this repository"),
        Err(error) => {
            eprintln!("plektaro: {error}");
            return refusal(StatusCode::INTERNAL_SERVER_ERROR, "the server's database failed");
        }
    }
    match lfs.blobs().get(&oid).await {
        Ok((size, stream)) => (
            [(header::CONTENT_TYPE, "application/octet-stream".to_owned()), (header::CONTENT_LENGTH, size.to_string())],
            Body::from_stream(stream),
        )
            .into_response(),
        Err(BlobError::NotFound) => refusal(StatusCode::NOT_FOUND, "the object is missing from the store"),
        Err(error) => {
            eprintln!("plektaro: {error}");
            refusal(StatusCode::INTERNAL_SERVER_ERROR, "the store of large files failed")
        }
    }
}

/// `POST /<owner>/<name>.git/info/lfs/locks/verify`, which git-lfs asks before it pushes: there are no locks (OPEN).
pub(crate) async fn verify_locks(
    State(shared): State<Shared>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = allowed(&shared, &headers, &owner, &name, Permission::Write).await {
        return response;
    }
    ([(header::CONTENT_TYPE, MEDIA_TYPE)], Json(serde_json::json!({ "ours": [], "theirs": [] }))).into_response()
}
