// SPDX-License-Identifier: AGPL-3.0-or-later
//! What one address may ask of the server: requests in a second, counted by kernoid's gate, and `git` at work for it at
//! once. The address is the client's: behind a proxy that is trusted, what that says it is.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    extract::{ConnectInfo, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{Next, from_fn_with_state},
    response::{IntoResponse, Response},
};
use http_body_util::BodyExt;
use kernoid_runtime::{
    ForwardedHeaders,
    net::IpNet,
    serve::{
        forwarded::{self, Client, Listener},
        gate::{self, Bodies, Gate},
        listener::scope,
    },
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};

use crate::ApiError;

const MIB: usize = 1 << 20;
/// Requests whose body a handler reads whole.
const SMALL: Bodies = Bodies { most: 4 * MIB, memory: 256 * MIB, timeout: Duration::from_secs(600) };
/// Those that stream through: pushes and large files. Their size is limited elsewhere, and they take no memory; so there is as
/// much of it as the gate can count.
const STREAMED: Bodies = Bodies { most: 1 << 46, memory: 1 << 60, timeout: Duration::from_secs(24 * 3600) };
/// One address has a quarter of the places for `git`, as of the gate's memory.
const SHARE: usize = 4;
/// How long a request waits for its place.
const TURN: Duration = Duration::from_secs(30);

/// The limits of a server.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Requests of one address in a second, after `burst` at once; 0 is no limit.
    pub requests_per_second: u32,
    pub burst: u32,
    /// How many requests have `git` at work at once, one address a quarter of them; 0 is no limit.
    pub git: usize,
    /// The proxies that say who asks (`X-Forwarded-For`).
    pub proxies: Vec<IpNet>,
}

/// The networks of `text`, separated by commas.
pub fn networks(text: &str) -> Result<Vec<IpNet>, String> {
    let named = text.split(',').map(str::trim).filter(|one| !one.is_empty());
    named.map(|one| one.parse().map_err(|error| format!("{one:?}: {error}"))).collect()
}

fn streamed(method: &Method, path: &str) -> bool {
    path.ends_with("/git-receive-pack")
        || path.ends_with("/git-upload-pack")
        || (method == Method::PUT
            && ["/info/lfs/objects/", "/files/", "/results/"].iter().any(|part| path.contains(part)))
}

/// Whether a request has `git` at work: Git's own protocol, archives, and what the API shows of a repository – but for
/// files that come from a store.
fn uses_git(path: &str) -> bool {
    let of_repository = match path.strip_prefix("/api/v1/") {
        Some(rest) => {
            let below = rest.strip_prefix("repos/").and_then(|rest| rest.splitn(3, '/').nth(2));
            return below.is_some_and(|below| {
                !["/files/", "/results/"].iter().any(|part| below.contains(part)) && !below.ends_with("/log")
            });
        }
        None => path.trim_start_matches('/').splitn(3, '/').nth(2).unwrap_or_default(),
    };
    matches!(of_repository, "info/refs" | "git-upload-pack" | "git-receive-pack")
        || of_repository.starts_with("archive/")
}

impl Limits {
    /// Holds what `router` answers to them. It must be served with the address of who connects.
    pub(crate) fn around(self, router: Router) -> Router {
        let listener =
            Listener { trusted_proxies: self.proxies.clone(), headers: ForwardedHeaders::XForwarded, tls: false };
        let gate = Gate::new(self.requests_per_second, self.burst, SMALL).with(STREAMED, streamed);
        let router = match self.git {
            0 => router,
            places => router.layer(from_fn_with_state(Arc::new(Places::new(places)), place)),
        };
        router
            .layer(from_fn_with_state(Arc::new(gate), gate::layer))
            .layer(from_fn_with_state(Arc::new(Untold::default()), tell_of_proxy))
            .layer(from_fn_with_state(listener, forwarded::layer))
    }
}

/// Whether the operator was told of a proxy that is not trusted.
#[derive(Debug, Default)]
struct Untold(AtomicBool);

/// Says once that a proxy is not trusted: all who come through it have one limit then.
async fn tell_of_proxy(State(told): State<Arc<Untold>>, request: Request, next: Next) -> Response {
    let peer = request.extensions().get::<ConnectInfo<std::net::SocketAddr>>().map(|peer| peer.0.ip());
    if request.headers().contains_key("x-forwarded-for")
        && let (Some(peer), Some(client)) = (peer, request.extensions().get::<Client>())
        && peer == client.address
        && !told.0.swap(true, Ordering::Relaxed)
    {
        eprintln!(
            "plektaro: requests with X-Forwarded-For come from {peer}, which is not in --trusted-proxies: if that is your \
             proxy, name it there – until then all who come through it share the limits of one address"
        );
    }
    next.run(request).await
}

/// Places for requests that have `git` at work.
#[derive(Debug)]
struct Places {
    whole: Arc<Semaphore>,
    share: usize,
    by_address: Mutex<HashMap<IpAddr, Arc<Semaphore>>>,
}

type Place = (OwnedSemaphorePermit, OwnedSemaphorePermit);

impl Places {
    fn new(places: usize) -> Self {
        let share = places.div_ceil(SHARE);
        Places { whole: Arc::new(Semaphore::new(places)), share, by_address: Mutex::default() }
    }

    /// Waits up to `turn` for a place: first among the address's own, so that who has them all is in nobody's way.
    async fn take(&self, address: IpAddr, turn: Duration) -> Option<Place> {
        let own = {
            let mut by_address = self.by_address.lock().expect("no panic while held");
            // Who has none and waits for none is forgotten.
            by_address.retain(|_, own| Arc::strong_count(own) > 1);
            by_address.entry(scope(address)).or_insert_with(|| Arc::new(Semaphore::new(self.share))).clone()
        };
        let both = async {
            let own = own.acquire_owned().await.ok()?;
            Some((own, self.whole.clone().acquire_owned().await.ok()?))
        };
        tokio::time::timeout(turn, both).await.ok().flatten()
    }
}

/// Gives a request that has `git` at work its place, until its answer is sent or whoever asked is gone.
async fn place(State(places): State<Arc<Places>>, request: Request, next: Next) -> Response {
    if !uses_git(request.uri().path()) {
        return next.run(request).await;
    }
    let client = request.extensions().get::<Client>();
    let address = client.map_or(IpAddr::from([0, 0, 0, 0]), |client| client.address);
    let Some(place) = places.take(address, TURN).await else {
        let busy = ApiError(StatusCode::SERVICE_UNAVAILABLE, "the server is busy; try again in a moment".into());
        let mut response = busy.into_response();
        response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("10"));
        return response;
    };
    // On its own, to its end: who goes away at once would else leave `git` behind at work, without a place.
    let answer = tokio::spawn(async move { (next.run(request).await, place) }).await;
    let Ok((answer, place)) = answer else {
        return ApiError(StatusCode::INTERNAL_SERVER_ERROR, "the server failed".into()).into_response();
    };
    let (sent, over) = oneshot::channel::<()>();
    tokio::spawn(async move {
        // Who reads nothing of the answer keeps the place no longer than `git` may work.
        let _ = tokio::time::timeout(plektaro_service::TRANSFER, over).await;
        drop(place);
    });
    // Dropped with the body, however that ends.
    answer.map(|body| {
        Body::new(body.map_err(move |error| {
            let _until_then = &sent;
            error
        }))
    })
}

#[cfg(test)]
mod tests {
    use axum::routing::get;
    use tower::ServiceExt;

    use super::*;

    #[test]
    fn what_has_git_at_work() {
        for path in [
            "/ada/notes.git/info/refs",
            "/ada/notes/git-upload-pack",
            "/ada/notes.git/git-receive-pack",
            "/ada/notes/archive/main.tar.gz",
            "/api/v1/repos/ada/notes/contents",
            "/api/v1/repos/ada/notes/pulls/3/merge",
        ] {
            assert!(uses_git(path), "{path}");
        }
        for path in [
            "/",
            "/ada/notes",
            "/ada/notes/info/lfs/objects/batch",
            "/ada/notes/releases/download/v1/notes.tar.gz",
            "/api/v1/repos",
            "/api/v1/repos/ada/notes",
            "/api/v1/repos/ada/notes/releases/v1/files/notes.tar.gz",
            "/api/v1/repos/ada/notes/runs/1/jobs/build/log",
            "/api/v1/queue/runners/1/claim",
        ] {
            assert!(!uses_git(path), "{path}");
        }
        assert!(streamed(&Method::POST, "/ada/notes.git/git-receive-pack"));
        assert!(streamed(&Method::PUT, "/api/v1/repos/ada/notes/releases/v1/files/notes.tar.gz"));
        assert!(!streamed(&Method::POST, "/api/v1/repos/ada/notes/issues"));
    }

    #[test]
    fn networks_are_read() {
        assert_eq!(networks("127.0.0.0/8, ::1/128").unwrap().len(), 2);
        assert!(networks("").unwrap().is_empty());
        assert!(networks("10.0.0.0/8,proxy").unwrap_err().contains("proxy"));
    }

    #[tokio::test]
    async fn an_address_has_a_quarter_of_the_places() {
        let places = Places::new(8);
        let [one, other] = [[192, 0, 2, 1], [192, 0, 2, 2]].map(IpAddr::from);
        let soon = Duration::from_millis(20);
        let first = places.take(one, soon).await.unwrap();
        let _second = places.take(one, soon).await.unwrap();
        assert!(places.take(one, soon).await.is_none());
        let _others = (places.take(other, soon).await.unwrap(), places.take(other, soon).await.unwrap());
        drop(first);
        assert!(places.take(one, soon).await.is_some());
        // All places are taken: nobody gets one, whoever asks.
        let mut taken = Vec::new();
        for last in 3.. {
            match places.take(IpAddr::from([192, 0, 2, last]), soon).await {
                Some(place) => taken.push(place),
                None => break,
            }
        }
        assert_eq!(taken.len(), 5);
        // An address that is gone is forgotten.
        drop(taken);
        let _ = places.take(other, soon).await;
        assert_eq!(places.by_address.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_place_is_held_until_the_answer_is_sent() {
        let places = Arc::new(Places::new(4));
        let router = Router::new()
            .route("/{owner}/{name}/info/refs", get(|| async { "refs" }))
            .layer(from_fn_with_state(places.clone(), place));
        let ask = || Request::get("/ada/notes/info/refs").body(Body::empty()).unwrap();
        let answer = router.clone().oneshot(ask()).await.unwrap();
        assert_eq!(places.whole.available_permits(), 3);
        assert_eq!(answer.into_body().collect().await.unwrap().to_bytes(), "refs");
        // Whoever goes away without reading gives it back, too.
        drop(router.oneshot(ask()).await.unwrap());
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(5)).await;
            if places.whole.available_permits() == 4 {
                return;
            }
        }
        panic!("{} places", places.whole.available_permits());
    }
}
