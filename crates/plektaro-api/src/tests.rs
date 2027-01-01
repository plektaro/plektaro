// SPDX-License-Identifier: AGPL-3.0-or-later
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use tower::ServiceExt;

use axum::http::HeaderMap;

use super::*;
use plektaro_service::Pulls;

async fn call(router: &Router, method: &str, uri: &str, body: Option<&str>) -> (StatusCode, String) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, if uri.ends_with("-pack") { "text/plain" } else { "application/json" })
        .body(body.map(|b| Body::from(b.to_owned())).unwrap_or_default())
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn health_and_unknown_paths() {
    let router = router(Workspace::new(), Mode::Open);
    assert_eq!(call(&router, "GET", "/api/v1/nothing", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&router, "GET", "/api/v1/health", None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(call(&router, "GET", "/api/v1/ready", None).await.0, StatusCode::NO_CONTENT);
}

#[test]
fn the_description_names_every_route() {
    let description = openapi();
    for path in ["/api/v1/repos", "/api/v1/repos/{owner}/{name}", "/api/v1/server"] {
        assert!(description.contains(path), "{path}");
    }
}

/// Runs `git` in `dir` without the user's configuration; panics with its output if it fails.
fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.org", "-c", "init.defaultBranch=main"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

#[tokio::test]
async fn the_web_app_answers_what_the_api_does_not() {
    let router = router(Workspace::new(), Mode::Open);
    for path in ["/", "/ada/notes/src/README.md"] {
        let page = router.clone().oneshot(Request::get(path).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(page.status(), StatusCode::OK, "{path}");
        assert_eq!(page.headers()[header::CONTENT_SECURITY_POLICY], POLICY);
        assert_eq!(page.headers()[header::CONTENT_TYPE], "text/html; charset=utf-8");
        assert_eq!(page.headers()[header::CACHE_CONTROL], "no-cache");
    }
    if WEB_APP.get("index.html").is_some() {
        assert_eq!(call(&router, "GET", "/assets/of-another-build.js", None).await.0, StatusCode::NOT_FOUND);
        assert!(call(&router, "GET", "/licenses.txt", None).await.1.contains("svelte"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn repositories_are_pushed_and_cloned_over_http() {
    let folder = std::env::temp_dir().join(format!("plektaro-api-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let router = router(Workspace::open(folder.join("data")).unwrap(), Mode::Open);

    let (status, body) = call(&router, "POST", "/api/v1/repos", Some(r#"{"owner":"ada","name":"notes"}"#)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body, r#"{"owner":"ada","name":"notes","path":"/ada/notes.git","private":false}"#);
    let (status, _) = call(&router, "POST", "/api/v1/repos", Some(r#"{"owner":"ada","name":"notes"}"#)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(&router, "POST", "/api/v1/repos", Some(r#"{"owner":"Ada","name":"x"}"#)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let private = Some(r#"{"owner":"ada","name":"x","private":true}"#);
    assert_eq!(call(&router, "POST", "/api/v1/repos", private).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = call(&router, "GET", "/ada/notes.git/info/refs", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the dumb protocol");
    let (status, _) = call(&router, "POST", "/ada/notes.git/git-receive-pack", Some("0000")).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "a push without git's content type");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/ada/notes.git", listener.local_addr().unwrap());
    let server = router.clone();
    tokio::spawn(async move { axum::serve(listener, server).await });

    tokio::task::spawn_blocking(move || {
        let work = folder.join("work");
        std::fs::create_dir(&work).unwrap();
        git(&work, &["init", "-q", "--object-format=sha256"]);
        std::fs::write(work.join("README.md"), "hello\n").unwrap();
        git(&work, &["add", "README.md"]);
        git(&work, &["commit", "-q", "-m", "First"]);
        git(&work, &["push", "-q", &url, "main"]);
        let head = git(&work, &["rev-parse", "HEAD"]);
        assert_eq!(head.trim().len(), 64, "a SHA-256 id");

        for (version, dir) in [("2", "clone-v2"), ("0", "clone-v0")] {
            let protocol = format!("protocol.version={version}");
            git(&folder, &["-c", &protocol, "clone", "-q", &url, dir]);
            assert_eq!(git(&folder.join(dir), &["rev-parse", "HEAD"]), head);
            assert_eq!(std::fs::read_to_string(folder.join(dir).join("README.md")).unwrap(), "hello\n");
        }

        std::fs::write(work.join("README.md"), "hello again\n").unwrap();
        git(&work, &["commit", "-q", "-am", "Second"]);
        git(&work, &["push", "-q", &url, "main"]);
        let clone = folder.join("clone-v2");
        git(&clone, &["pull", "-q", "--ff-only"]);
        assert_eq!(git(&clone, &["rev-parse", "HEAD"]), git(&work, &["rev-parse", "HEAD"]));
    })
    .await
    .unwrap();

    // A long request comes compressed; git itself does that with many references.
    let fetch = |encoding: &'static str, body: Vec<u8>| {
        let request = Request::post("/ada/notes.git/git-upload-pack")
            .header(header::CONTENT_TYPE, "application/x-git-upload-pack-request")
            .header(header::CONTENT_ENCODING, encoding)
            .header("git-protocol", "version=2");
        router.clone().oneshot(request.body(Body::from(body)).unwrap())
    };
    let ask = b"0014command=ls-refs\n0018object-format=sha2560000";
    let compressed = kernoid_codec::deflate::gzip::deflate(ask);
    let answer = fetch("gzip", compressed.clone()).await.unwrap();
    assert_eq!(answer.status(), StatusCode::OK);
    let answer = answer.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&answer).contains("refs/heads/main"), "{answer:?}");
    let cut = compressed[..compressed.len() - 1].to_vec();
    assert!(fetch("gzip", cut).await.unwrap().status().is_client_error(), "a checksum cut off");
    assert_eq!(fetch("br", ask.to_vec()).await.unwrap().status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let (_, body) = call(&router, "GET", "/api/v1/repos", None).await;
    assert_eq!(body, r#"[{"owner":"ada","name":"notes","path":"/ada/notes.git","private":false}]"#);

    // What was pushed is read through the API.
    let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    let refs = json(&call(&router, "GET", "/api/v1/repos/ada/notes/refs", None).await.1);
    assert_eq!(refs["default"], "main");
    let head = refs["branches"][0]["commit"].as_str().unwrap().to_owned();
    let root = json(&call(&router, "GET", "/api/v1/repos/ada/notes/contents", None).await.1);
    assert_eq!((root["type"].as_str(), root["commit"].as_str()), (Some("tree"), Some(head.as_str())));
    assert_eq!(root["entries"][0]["name"], "README.md");
    let file = json(&call(&router, "GET", "/api/v1/repos/ada/notes/contents?ref=main&path=README.md", None).await.1);
    assert_eq!((file["type"].as_str(), file["text"].as_str()), (Some("file"), Some("hello again\n")));
    let (status, raw) = call(&router, "GET", "/api/v1/repos/ada/notes/raw?path=README.md", None).await;
    assert_eq!((status, raw.as_str()), (StatusCode::OK, "hello again\n"));
    // And as an archive, by whatever names the commit; the answer names the address that never changes.
    let archive = |reference: String| {
        let request =
            Request::get(format!("/ada/notes/archive/{reference}.tar.gz")).header(header::HOST, "code.example");
        router.clone().oneshot(request.header("x-forwarded-proto", "https").body(Body::empty()).unwrap())
    };
    for reference in ["main", "refs/heads/main", &head, &head[..7]] {
        let answer = archive(reference.to_owned()).await.unwrap();
        assert_eq!(answer.status(), StatusCode::OK, "{reference}");
        let link = format!("<https://code.example/ada/notes/archive/{head}.tar.gz>; rel=\"immutable\"");
        assert_eq!(answer.headers()[header::LINK], link.as_str());
        let bytes = answer.into_body().collect().await.unwrap().to_bytes();
        let tar = kernoid_codec::deflate::gzip::inflate_at_most(&bytes, 1 << 20).unwrap();
        assert!(String::from_utf8_lossy(&tar).contains("hello again\n"));
    }
    let other = if head.starts_with('0') { "1111111" } else { "0000000" };
    for missing in ["nope", "refs/tags/main", "main~1", "refs/heads/nope", &head[..6], other] {
        assert_eq!(archive(missing.to_owned()).await.unwrap().status(), StatusCode::NOT_FOUND, "{missing}");
    }
    assert_eq!(call(&router, "GET", "/ada/notes/archive/main.zip", None).await.0, StatusCode::NOT_FOUND);
    for missing in ["contents?path=nothing", "contents?ref=HEAD~1", "raw?path=", "commits?ref=nope"] {
        let (status, _) = call(&router, "GET", &format!("/api/v1/repos/ada/notes/{missing}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    }
    let (status, _) = call(&router, "GET", "/api/v1/repos/ada/notes/contents?path=../x", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(call(&router, "GET", "/api/v1/repos/ada/none/refs", None).await.0, StatusCode::NOT_FOUND);
    let commits = json(&call(&router, "GET", "/api/v1/repos/ada/notes/commits?limit=1", None).await.1);
    assert_eq!(commits.as_array().unwrap().len(), 1);
    assert_eq!((commits[0]["id"].as_str(), commits[0]["summary"].as_str()), (Some(head.as_str()), Some("Second")));
    let first = commits[0]["parents"][0].as_str().unwrap().to_owned();
    let shown = json(&call(&router, "GET", &format!("/api/v1/repos/ada/notes/commits/{head}"), None).await.1);
    assert_eq!(shown["commit"]["author"]["email"], "test@example.org");
    let file = &shown["diff"]["files"][0];
    assert_eq!((file["change"].as_str(), file["new_path"].as_str()), (Some("modified"), Some("README.md")));
    let lines: Vec<_> = file["hunks"][0]["lines"].as_array().unwrap().iter().map(|l| l["kind"].clone()).collect();
    assert_eq!(lines, [json(r#""deleted""#), json(r#""added""#)]);
    let shown = json(&call(&router, "GET", &format!("/api/v1/repos/ada/notes/commits/{first}"), None).await.1);
    assert_eq!(shown["diff"]["files"][0]["change"], "added");
    let (status, _) = call(&router, "GET", "/api/v1/repos/ada/notes/commits/main", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "only full ids");
}

/// A request with headers, and what came back.
async fn send(router: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, String) {
    let response = router.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    (parts.status, parts.headers, String::from_utf8(bytes.to_vec()).unwrap())
}

fn json_request(method: &str, uri: &str, auth: Option<(&str, &str)>, body: Option<&str>) -> Request<Body> {
    let mut request = Request::builder().method(method).uri(uri).header(header::CONTENT_TYPE, "application/json");
    if let Some((name, value)) = auth {
        request = request.header(name, value);
    }
    request.body(body.map(|b| Body::from(b.to_owned())).unwrap_or_default()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn accounts_push_with_their_tokens_only_to_their_own() {
    let folder = std::env::temp_dir().join(format!("plektaro-api-accounts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let workspace = Workspace::open(folder.join("data")).unwrap();
    let accounts = Accounts::connect(&folder.join("data"), None).await.unwrap();
    accounts.create("ada", Some("Ada"), None).await.unwrap();
    accounts.create("lin", None, None).await.unwrap();
    let ada = accounts.add_token("ada", "test").await.unwrap().1;
    let lin = accounts.add_token("lin", "test").await.unwrap().1;
    let database = accounts.database().clone();
    let operator = accounts.clone();
    let router = router(workspace, Mode::Accounts { accounts, login: None });
    let bearer = |token: &str| format!("Bearer {token}");
    assert_eq!(call(&router, "GET", "/api/v1/ready", None).await.0, StatusCode::NO_CONTENT);

    let notes = Some(r#"{"owner":"ada","name":"notes"}"#);
    assert_eq!(send(&router, json_request("POST", "/api/v1/repos", None, notes)).await.0, StatusCode::UNAUTHORIZED);
    let as_lin = Some(("authorization", bearer(&lin)));
    let as_lin = as_lin.as_ref().map(|(n, v)| (*n, v.as_str()));
    assert_eq!(send(&router, json_request("POST", "/api/v1/repos", as_lin, notes)).await.0, StatusCode::FORBIDDEN);
    let wrong = Some(("authorization", "Bearer plk_wrong"));
    assert_eq!(send(&router, json_request("GET", "/api/v1/user", wrong, None)).await.0, StatusCode::UNAUTHORIZED);
    let as_ada = bearer(&ada);
    let as_ada = Some(("authorization", as_ada.as_str()));
    let (status, _, body) = send(&router, json_request("POST", "/api/v1/repos", as_ada, notes)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (_, _, body) = send(&router, json_request("GET", "/api/v1/user", as_ada, None)).await;
    assert_eq!(body, r#"{"handle":"ada","name":"Ada"}"#);
    let (_, _, body) = send(&router, json_request("GET", "/api/v1/server", None, None)).await;
    assert_eq!(body, r#"{"accounts":true,"login":null,"key":null}"#);

    // Tokens and keys through the API.
    let (status, _, body) =
        send(&router, json_request("POST", "/api/v1/user/tokens", as_ada, Some(r#"{"title":"laptop"}"#))).await;
    assert_eq!(status, StatusCode::CREATED);
    let made: TokenView = serde_json::from_str(&body).unwrap();
    let laptop = made.token.unwrap();
    let (_, _, body) = send(&router, json_request("GET", "/api/v1/user/tokens", as_ada, None)).await;
    assert!(!body.contains("plk_") && body.contains("laptop"), "{body}");
    let path = format!("/api/v1/user/tokens/{}", made.id);
    assert_eq!(send(&router, json_request("DELETE", &path, as_ada, None)).await.0, StatusCode::OK);
    let gone = format!("Bearer {laptop}");
    assert_eq!(
        send(&router, json_request("GET", "/api/v1/user", Some(("authorization", &gone)), None)).await.0,
        StatusCode::UNAUTHORIZED
    );
    let key = r#"{"title":"laptop","key":"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBoTW9Y3o4m+gq4CnwYyvT4Bc6Jp4gL0d3Gq1R0+9Cki ada"}"#;
    assert_eq!(
        send(&router, json_request("POST", "/api/v1/user/keys", as_ada, Some(key))).await.0,
        StatusCode::CREATED
    );
    let bad = r#"{"title":"x","key":"ssh-ed25519 AAAA"}"#;
    assert_eq!(
        send(&router, json_request("POST", "/api/v1/user/keys", as_ada, Some(bad))).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = router.clone();
    tokio::spawn(async move { axum::serve(listener, server).await });

    tokio::task::spawn_blocking(move || {
        let anonymous = format!("http://{address}/ada/notes.git");
        let with = |who: &str, token: &str| format!("http://{who}:{token}@{address}/ada/notes.git");
        let work = folder.join("work");
        std::fs::create_dir(&work).unwrap();
        git(&work, &["init", "-q", "--object-format=sha256"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "First"]);
        let refused = |url: &str, why: &str| {
            let output = std::process::Command::new("git")
                .args(["push", "-q", url, "main"])
                .current_dir(&work)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success() && text.contains(why), "{why}: {text}");
        };
        refused(&anonymous, "terminal prompts disabled");
        refused(&with("lin", &lin), "403");
        refused(&with("ada", "plk_wrong"), "Authentication failed");
        git(&work, &["push", "-q", &with("ada", &ada), "main"]);
        // Everyone reads.
        git(&folder, &["clone", "-q", &anonymous, "clone"]);
        assert_eq!(git(&folder.join("clone"), &["rev-parse", "HEAD"]), git(&work, &["rev-parse", "HEAD"]));
    })
    .await
    .unwrap();

    // Blocked by the operator, her token opens nothing, not even what everyone may read; hers is still there.
    operator.set_blocked("ada", true).await.unwrap();
    for path in ["/api/v1/user", "/api/v1/repos/ada/notes"] {
        let (status, _, body) = send(&router, json_request("GET", path, as_ada, None)).await;
        assert!(status == StatusCode::FORBIDDEN && body.contains("blocked"), "{path}: {status} {body}");
    }
    assert_eq!(call(&router, "GET", "/api/v1/repos/ada/notes", None).await.0, StatusCode::OK);
    operator.set_blocked("ada", false).await.unwrap();
    assert_eq!(send(&router, json_request("GET", "/api/v1/user", as_ada, None)).await.0, StatusCode::OK);

    // Without its database, the server is not ready – though it runs.
    if let plektaro_service::Database::Sqlite(pool) = &database {
        pool.close().await;
    }
    assert_eq!(call(&router, "GET", "/api/v1/ready", None).await.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(call(&router, "GET", "/api/v1/health", None).await.0, StatusCode::NO_CONTENT);
}

#[tokio::test(flavor = "multi_thread")]
async fn organisations_teams_and_private_repositories() {
    let folder = std::env::temp_dir().join(format!("plektaro-api-orgs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let workspace = Workspace::open(folder.join("data")).unwrap();
    let accounts = Accounts::connect(&folder.join("data"), None).await.unwrap();
    let mut tokens = std::collections::HashMap::new();
    for who in ["ada", "lin", "sam"] {
        accounts.create(who, None, None).await.unwrap();
        tokens.insert(who, format!("Bearer {}", accounts.add_token(who, "test").await.unwrap().1));
    }
    let router = router(workspace, Mode::Accounts { accounts, login: None });
    let as_ = |who: &str, method: &str, uri: &str, body: Option<&str>| {
        let auth = tokens.get(who).map(|t| ("authorization", t.as_str()));
        json_request(method, uri, auth, body)
    };
    let status = |request| async { send(&router, request).await.0 };
    let body = |request| async { send(&router, request).await.2 };

    // Ada makes an organisation; its handle is taken for people too.
    assert_eq!(status(as_("ada", "POST", "/api/v1/orgs", Some(r#"{"handle":"falk"}"#))).await, StatusCode::CREATED);
    assert_eq!(status(as_("lin", "POST", "/api/v1/orgs", Some(r#"{"handle":"falk"}"#))).await, StatusCode::CONFLICT);
    assert_eq!(status(as_("", "POST", "/api/v1/orgs", Some(r#"{"handle":"x"}"#))).await, StatusCode::UNAUTHORIZED);
    let member = Some(r#"{"role":"member"}"#);
    assert_eq!(status(as_("ada", "PUT", "/api/v1/orgs/falk/members/lin", member)).await, StatusCode::OK);
    assert_eq!(status(as_("lin", "PUT", "/api/v1/orgs/falk/members/sam", member)).await, StatusCode::FORBIDDEN);
    assert_eq!(status(as_("sam", "GET", "/api/v1/orgs/falk/members", None)).await, StatusCode::NOT_FOUND);
    assert_eq!(
        body(as_("lin", "GET", "/api/v1/user/orgs", None)).await,
        r#"[{"handle":"falk","name":null,"role":"member"}]"#
    );
    assert_eq!(
        status(as_("ada", "DELETE", "/api/v1/orgs/falk/members/ada", None)).await,
        StatusCode::CONFLICT,
        "the last owner"
    );

    // Lin, a member, makes a private repository of it: only members see it.
    let site = Some(r#"{"owner":"falk","name":"site","private":true}"#);
    assert_eq!(status(as_("sam", "POST", "/api/v1/repos", site)).await, StatusCode::FORBIDDEN);
    assert_eq!(status(as_("lin", "POST", "/api/v1/repos", site)).await, StatusCode::CREATED);
    assert_eq!(body(as_("", "GET", "/api/v1/repos", None)).await, "[]");
    assert_eq!(body(as_("sam", "GET", "/api/v1/repos", None)).await, "[]");
    assert!(body(as_("ada", "GET", "/api/v1/repos", None)).await.contains(r#""name":"site""#));
    assert_eq!(status(as_("", "GET", "/api/v1/repos/falk/site", None)).await, StatusCode::NOT_FOUND);
    assert!(body(as_("lin", "GET", "/api/v1/repos/falk/site", None)).await.contains(r#""permission":"read""#));
    assert!(body(as_("ada", "GET", "/api/v1/repos/falk/site", None)).await.contains(r#""permission":"admin""#));

    // A team gives Lin write.
    let write = Some(r#"{"permission":"write"}"#);
    assert_eq!(status(as_("ada", "PUT", "/api/v1/orgs/falk/teams/web", write)).await, StatusCode::OK);
    assert_eq!(status(as_("ada", "PUT", "/api/v1/orgs/falk/teams/web/members/lin", None)).await, StatusCode::OK);
    assert_eq!(
        status(as_("ada", "PUT", "/api/v1/orgs/falk/teams/web/members/sam", None)).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let team = body(as_("ada", "PUT", "/api/v1/orgs/falk/teams/web/repos/site", None)).await;
    assert_eq!(team, r#"{"name":"web","permission":"write","all_repos":false,"members":["lin"],"repos":["site"]}"#);
    assert!(body(as_("lin", "GET", "/api/v1/repos/falk/site", None)).await.contains(r#""permission":"write""#));
    assert_eq!(status(as_("lin", "PATCH", "/api/v1/repos/falk/site", Some("{}"))).await, StatusCode::FORBIDDEN);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = router.clone();
    tokio::spawn(async move { axum::serve(listener, server).await });
    let secret = |who: &str| tokens[who].trim_start_matches("Bearer ").to_owned();
    let url = move |who: &str, token: &str| match who {
        "" => format!("http://{address}/falk/site.git"),
        _ => format!("http://{who}:{token}@{address}/falk/site.git"),
    };
    let run = |dir: std::path::PathBuf, args: Vec<String>| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .unwrap()
    };
    let clone = |who: &str, dir: &str| {
        let (folder, url) = (folder.clone(), url(who, &if who.is_empty() { String::new() } else { secret(who) }));
        let dir = dir.to_owned();
        async move {
            tokio::task::spawn_blocking(move || run(folder, vec!["clone".into(), "-q".into(), url, dir])).await.unwrap()
        }
    };
    let (lin_url, work) = (url("lin", &secret("lin")), folder.join("work"));
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir(&work).unwrap();
        git(&work, &["init", "-q", "--object-format=sha256"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "First"]);
        git(&work, &["push", "-q", &lin_url, "main"]);
        git(&work, &["checkout", "-q", "-b", "page"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "A page"]);
        git(&work, &["push", "-q", &lin_url, "page"]);
    })
    .await
    .unwrap();
    let text = |output: std::process::Output| String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(text(clone("sam", "sam-1").await).contains("not found"));
    // Reading it through the API is reading it too.
    assert_eq!(status(as_("lin", "GET", "/api/v1/repos/falk/site/commits", None)).await, StatusCode::OK);
    assert_eq!(status(as_("sam", "GET", "/api/v1/repos/falk/site/commits", None)).await, StatusCode::NOT_FOUND);
    assert_eq!(status(as_("", "GET", "/api/v1/repos/falk/site/refs", None)).await, StatusCode::NOT_FOUND);
    // Pull requests: Lin, who may write, opens one; Ada reviews it, Lin may not approve their own; others see none.
    let page = Some(r#"{"title":"A page","base":"main","head":"page"}"#);
    assert_eq!(status(as_("lin", "POST", "/api/v1/repos/falk/site/pulls", page)).await, StatusCode::CREATED);
    assert_eq!(status(as_("sam", "GET", "/api/v1/repos/falk/site/pulls", None)).await, StatusCode::NOT_FOUND);
    assert_eq!(status(as_("", "GET", "/api/v1/repos/falk/site/pulls/1", None)).await, StatusCode::NOT_FOUND);
    let page = serde_json::from_str::<serde_json::Value>(
        &body(as_("ada", "GET", "/api/v1/repos/falk/site/pulls/1", None)).await,
    )
    .unwrap();
    let approve = format!(r#"{{"head":{},"verdict":"approve"}}"#, page["compare"]["head_commit"]);
    let approve = Some(approve.as_str());
    let own = status(as_("lin", "POST", "/api/v1/repos/falk/site/pulls/1/reviews", approve)).await;
    assert_eq!(own, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        status(as_("ada", "POST", "/api/v1/repos/falk/site/pulls/1/reviews", approve)).await,
        StatusCode::CREATED
    );
    let detail = body(as_("ada", "GET", "/api/v1/repos/falk/site/pulls/1", None)).await;
    assert!(detail.contains(r#""author":"lin""#) && detail.contains(r#""verdict":"approve""#), "{detail}");
    assert!(text(clone("", "anonymous-1").await).contains("terminal prompts disabled"));

    // A collaborator reads; then the repository is public.
    let read = Some(r#"{"permission":"read"}"#);
    let path = "/api/v1/repos/falk/site/collaborators/sam";
    assert_eq!(status(as_("lin", "PUT", path, read)).await, StatusCode::FORBIDDEN);
    assert_eq!(status(as_("ada", "PUT", path, read)).await, StatusCode::OK);
    assert!(clone("sam", "sam-2").await.status.success());
    assert_eq!(
        body(as_("ada", "GET", "/api/v1/repos/falk/site/collaborators", None)).await,
        r#"[{"handle":"sam","permission":"read"}]"#
    );
    let public = Some(r#"{"private":false}"#);
    assert!(body(as_("ada", "PATCH", "/api/v1/repos/falk/site", public)).await.contains(r#""private":false"#));
    assert!(clone("", "anonymous-2").await.status.success());
    let _ = std::fs::remove_dir_all(&folder);
}

mod provider {
    //! An OpenID provider for the test, as in kernoid-auth's own: one RSA key, tokens for the codes the test gives.

    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    use aws_lc_rs::{
        rand::SystemRandom,
        rsa::{KeyPair, KeySize},
        signature::{KeyPair as _, RSA_PKCS1_SHA256},
    };
    use axum::{
        Form, Json, Router,
        extract::State,
        http::StatusCode,
        routing::{get, post},
    };
    use kernoid_codec::base64::URL_SAFE_NO_PAD;
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};

    pub const CLIENT: &str = "plektaro";

    #[derive(Clone)]
    pub struct Provider {
        pub issuer: String,
        key: Arc<KeyPair>,
        /// code → (PKCE challenge, nonce)
        pub codes: Arc<Mutex<HashMap<String, (String, String)>>>,
    }

    impl Provider {
        fn sign(&self, claims: &Value) -> String {
            let header = json!({ "alg": "RS256", "kid": "k1", "typ": "JWT" });
            let input = format!(
                "{}.{}",
                URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap()),
                URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap())
            );
            let mut signature = vec![0; self.key.public_modulus_len()];
            self.key.sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), input.as_bytes(), &mut signature).unwrap();
            format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature))
        }
    }

    async fn discovery(State(provider): State<Provider>) -> Json<Value> {
        let issuer = &provider.issuer;
        Json(json!({ "issuer": issuer, "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": format!("{issuer}/token"), "jwks_uri": format!("{issuer}/keys"),
            "authorization_response_iss_parameter_supported": true }))
    }

    async fn keys(State(provider): State<Provider>) -> Json<Value> {
        let public = provider.key.public_key();
        Json(json!({ "keys": [{ "kty": "RSA", "kid": "k1", "use": "sig", "alg": "RS256",
            "n": URL_SAFE_NO_PAD.encode(public.modulus().big_endian_without_leading_zero()),
            "e": URL_SAFE_NO_PAD.encode(public.exponent().big_endian_without_leading_zero()) }] }))
    }

    async fn token(
        State(provider): State<Provider>,
        Form(form): Form<HashMap<String, String>>,
    ) -> (StatusCode, Json<Value>) {
        let Some((challenge, nonce)) = provider.codes.lock().unwrap().remove(&form["code"]) else {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid_grant" })));
        };
        if URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())) != challenge {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid_grant" })));
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let claims = json!({ "iss": provider.issuer, "sub": "account-1", "aud": CLIENT, "iat": now, "exp": now + 300,
            "nonce": nonce, "name": "Ada" });
        (StatusCode::OK, Json(json!({ "id_token": provider.sign(&claims), "token_type": "Bearer" })))
    }

    pub async fn start() -> Provider {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let key = Arc::new(KeyPair::generate(KeySize::Rsa2048).unwrap());
        let provider = Provider { issuer, key, codes: Default::default() };
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/keys", get(keys))
            .route("/token", post(token))
            .with_state(provider.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        provider
    }
}

fn set_cookie(headers: &HeaderMap, name: &str) -> String {
    headers
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap())
        .find(|value| value.starts_with(&format!("{name}=")))
        .and_then(|value| value.split(';').next())
        .unwrap()
        .to_owned()
}

fn query(url: &str, name: &str) -> String {
    url::Url::parse(url).unwrap().query_pairs().find(|(key, _)| key == name).unwrap().1.into_owned()
}

#[tokio::test]
async fn people_log_in_with_their_provider_and_choose_a_handle() {
    let provider = provider::start().await;
    let folder = std::env::temp_dir().join(format!("plektaro-api-login-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let settings = LoginSettings {
        issuer: provider.issuer.clone(),
        client_id: provider::CLIENT.into(),
        client_secret: Some("secret".into()),
        redirect_uri: "http://code.test/auth/callback".into(),
        scopes: vec!["profile".into()],
        roles_claim: None,
        allow_private: true,
        trust_proxy: false,
    };
    let accounts = Accounts::connect(&folder.join("data"), None).await.unwrap();
    let sessions = crate::sessions::open(accounts.database()).await.unwrap();
    let mode = Mode::with_login(accounts, settings.clone(), sessions).unwrap();
    let router = router(Workspace::open(folder.join("data")).unwrap(), mode);
    let (_, _, body) = send(&router, json_request("GET", "/api/v1/server", None, None)).await;
    assert_eq!(body, r#"{"accounts":true,"login":"/auth/login","key":null}"#);

    // The login, as a browser goes it.
    let (status, headers, _) = send(&router, json_request("GET", "/auth/login?next=/ada", None, None)).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let location = headers[header::LOCATION].to_str().unwrap().to_owned();
    let pending = set_cookie(&headers, "kernoid-auth-login");
    provider.codes.lock().unwrap().insert("c1".into(), (query(&location, "code_challenge"), query(&location, "nonce")));
    // The provider says that it names itself in its answer (RFC 9207): without that, or with another's name, it is not its.
    let state = query(&location, "state");
    for other in ["", "&iss=https://other.example", "&code=c2"] {
        let forged = format!("/auth/callback?code=c1&state={state}{other}");
        let (status, headers, _) = send(&router, json_request("GET", &forged, Some(("cookie", &pending)), None)).await;
        assert!(status.is_client_error(), "{other}: {status}");
        assert!(!headers.contains_key(header::SET_COOKIE), "{other}: no session");
    }
    let back = format!("/auth/callback?code=c1&state={state}&iss={}", provider.issuer);
    let (status, headers, body) = send(&router, json_request("GET", &back, Some(("cookie", &pending)), None)).await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    let session = set_cookie(&headers, "kernoid-auth");

    let with_session = |method: &str, uri: &str, csrf: bool, body: Option<&str>| {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::COOKIE, &session);
        if csrf {
            request = request.header("kernoid-csrf", "1");
        }
        request.body(body.map(|b| Body::from(b.to_owned())).unwrap_or_default()).unwrap()
    };
    // Logged in, without an account yet; it is made with the handle the person chooses.
    assert_eq!(send(&router, with_session("GET", "/api/v1/user", false, None)).await.0, StatusCode::NOT_FOUND);
    let handle = Some(r#"{"handle":"ada"}"#);
    assert_eq!(send(&router, with_session("POST", "/api/v1/user", false, handle)).await.0, StatusCode::FORBIDDEN);
    let (status, _, body) = send(&router, with_session("POST", "/api/v1/user", true, handle)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body, r#"{"handle":"ada","name":"Ada"}"#);
    assert_eq!(
        send(&router, with_session("POST", "/api/v1/user", true, Some(r#"{"handle":"ada2"}"#))).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        send(&router, with_session("GET", "/api/v1/user", false, None)).await.2,
        r#"{"handle":"ada","name":"Ada"}"#
    );
    let notes = Some(r#"{"owner":"ada","name":"notes"}"#);
    assert_eq!(send(&router, with_session("POST", "/api/v1/repos", true, notes)).await.0, StatusCode::CREATED);
    let (status, _, body) =
        send(&router, with_session("POST", "/api/v1/user/tokens", true, Some(r#"{"title":"git"}"#))).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(body.contains("\"token\":\"plk_"), "{body}");

    // A restart: the session is in the server's database, and still holds.
    drop(router);
    let accounts = Accounts::connect(&folder.join("data"), None).await.unwrap();
    let sessions = crate::sessions::open(accounts.database()).await.unwrap();
    let mode = Mode::with_login(accounts, settings, sessions).unwrap();
    let router = crate::router(Workspace::open(folder.join("data")).unwrap(), mode);
    assert_eq!(
        send(&router, with_session("GET", "/api/v1/user", false, None)).await.2,
        r#"{"handle":"ada","name":"Ada"}"#
    );
    // Logged out, it holds no more.
    let (status, _, _) = send(&router, with_session("POST", "/auth/logout", true, None)).await;
    assert!(status.is_redirection() || status.is_success(), "{status}");
    assert_eq!(send(&router, with_session("GET", "/api/v1/user", false, None)).await.0, StatusCode::UNAUTHORIZED);
    let _ = std::fs::remove_dir_all(&folder);
}

#[tokio::test(flavor = "multi_thread")]
async fn pull_requests_are_opened_reviewed_and_merged() {
    let folder = std::env::temp_dir().join(format!("plektaro-api-pulls-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let data = folder.join("data");
    let workspace = Workspace::open(&data).unwrap();
    let pulls = Pulls::new(plektaro_service::Database::open(&data, None).await.unwrap());
    let router = router_full(workspace, Mode::Open, None, Some(pulls), None, None);
    let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    assert_eq!(
        call(&router, "POST", "/api/v1/repos", Some(r#"{"owner":"ada","name":"notes"}"#)).await.0,
        StatusCode::CREATED
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/ada/notes.git", listener.local_addr().unwrap());
    let server = router.clone();
    tokio::spawn(async move { axum::serve(listener, server).await });
    let work = folder.join("work");
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir(&work).unwrap();
        git(&work, &["init", "-q", "--object-format=sha256"]);
        std::fs::write(work.join("a.txt"), "one\ntwo\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", "Start"]);
        git(&work, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(work.join("b.txt"), "new\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", "Add b"]);
        git(&work, &["checkout", "-q", "-b", "clash", "main"]);
        std::fs::write(work.join("a.txt"), "one\nzwei\n").unwrap();
        git(&work, &["commit", "-q", "-am", "Clash"]);
        git(&work, &["checkout", "-q", "-b", "other", "main"]);
        std::fs::write(work.join("a.txt"), "one\ndeux\n").unwrap();
        git(&work, &["commit", "-q", "-am", "Other"]);
        git(&work, &["push", "-q", &url, "main", "feature", "clash", "other"]);
    })
    .await
    .unwrap();

    let compare = json(&call(&router, "GET", "/api/v1/repos/ada/notes/compare?base=main&head=feature", None).await.1);
    assert_eq!((compare["total"].as_u64(), compare["mergeable"]["clean"].as_bool()), (Some(1), Some(true)));
    assert_eq!(compare["commits"][0]["summary"], "Add b");

    let new = |title: &str, head: &str| format!(r#"{{"title":"{title}","body":"Why.","base":"main","head":"{head}"}}"#);
    let (status, body) = call(&router, "POST", "/api/v1/repos/ada/notes/pulls", Some(&new("Add b", "feature"))).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(json(&body)["number"], 1);
    let (status, _) = call(&router, "POST", "/api/v1/repos/ada/notes/pulls", Some(&new("Again", "feature"))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(&router, "POST", "/api/v1/repos/ada/notes/pulls", Some(&new("Nothing", "nope"))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        call(&router, "POST", "/api/v1/repos/ada/notes/pulls", Some(&new("Clash", "clash"))).await.0,
        StatusCode::CREATED
    );
    assert_eq!(
        call(&router, "POST", "/api/v1/repos/ada/notes/pulls", Some(&new("Other", "other"))).await.0,
        StatusCode::CREATED
    );
    let listed = json(&call(&router, "GET", "/api/v1/repos/ada/notes/pulls", None).await.1);
    assert_eq!(listed.as_array().unwrap().len(), 3);

    let detail = json(&call(&router, "GET", "/api/v1/repos/ada/notes/pulls/1", None).await.1);
    assert_eq!((detail["pull"]["state"].as_str(), detail["compare"]["total"].as_u64()), (Some("open"), Some(1)));
    let head = detail["compare"]["head_commit"].as_str().unwrap().to_owned();
    let diff = json(&call(&router, "GET", "/api/v1/repos/ada/notes/pulls/1/diff", None).await.1);
    assert_eq!(
        (diff["files"][0]["new_path"].as_str(), diff["files"][0]["change"].as_str()),
        (Some("b.txt"), Some("added"))
    );

    let on_line = format!(r#"{{"body":"Why new?","path":"b.txt","line":1,"side":"new","commit":"{head}"}}"#);
    assert_eq!(
        call(&router, "POST", "/api/v1/repos/ada/notes/pulls/1/comments", Some(&on_line)).await.0,
        StatusCode::CREATED
    );
    let half = r#"{"body":"x","path":"b.txt"}"#;
    assert_eq!(
        call(&router, "POST", "/api/v1/repos/ada/notes/pulls/1/comments", Some(half)).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    // Only the head one saw is reviewed: not one that is not named, nor another.
    let reviews = "/api/v1/repos/ada/notes/pulls/1/reviews";
    let of = |head: &str| format!(r#"{{"head":"{head}","verdict":"approve"}}"#);
    let unnamed = r#"{"verdict":"approve"}"#;
    assert_eq!(call(&router, "POST", reviews, Some(unnamed)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let earlier = detail["compare"]["base_commit"].as_str().unwrap();
    let (status, body) = call(&router, "POST", reviews, Some(&of(earlier))).await;
    assert!(status == StatusCode::CONFLICT && body.contains("feature is at") && body.contains("by now"), "{body}");
    assert_eq!(call(&router, "POST", reviews, Some(&of(&head))).await.0, StatusCode::CREATED);
    let detail = json(&call(&router, "GET", "/api/v1/repos/ada/notes/pulls/1", None).await.1);
    assert_eq!(detail["reviews"].as_array().unwrap().len(), 1);
    assert_eq!(detail["reviews"][0]["commit"].as_str(), Some(head.as_str()));
    assert_eq!(detail["comments"][0]["line"], 1);

    // Merged with a merge commit: main moves, and the pull request remembers what it merged.
    // Only the head one saw is merged: not one that is not named, nor another.
    let merge = "/api/v1/repos/ada/notes/pulls/1/merge";
    let of = |head: &str, method: &str| format!(r#"{{"head":"{head}","method":"{method}"}}"#);
    assert_eq!(call(&router, "POST", merge, Some("{}")).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let earlier = detail["compare"]["base_commit"].as_str().unwrap();
    let (status, body) = call(&router, "POST", merge, Some(&of(earlier, "merge"))).await;
    assert!(status == StatusCode::CONFLICT && body.contains("feature is at") && body.contains("by now"), "{body}");
    let still = json(&call(&router, "GET", "/api/v1/repos/ada/notes/pulls/1", None).await.1);
    assert_eq!((&still["pull"]["state"], &still["compare"]), (&"open".into(), &detail["compare"]));
    let (status, body) = call(&router, "POST", merge, Some(&of(&head, "merge"))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let merged = json(&body);
    assert_eq!((merged["state"].as_str(), merged["head_commit"].as_str()), (Some("merged"), Some(head.as_str())));
    let main = json(&call(&router, "GET", "/api/v1/repos/ada/notes/refs", None).await.1)["branches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["name"] == "main")
        .unwrap()["commit"]
        .clone();
    assert_eq!(main, merged["merge_commit"]);
    let shown = json(
        &call(&router, "GET", &format!("/api/v1/repos/ada/notes/commits/{}", main.as_str().unwrap()), None).await.1,
    );
    assert_eq!(shown["commit"]["summary"], "Merge pull request #1 from feature");
    assert_eq!(shown["commit"]["parents"].as_array().unwrap().len(), 2);
    // A merged one still shows what it brought.
    let detail = json(&call(&router, "GET", "/api/v1/repos/ada/notes/pulls/1", None).await.1);
    assert_eq!((detail["compare"]["total"].as_u64(), detail["compare"]["mergeable"].is_null()), (Some(1), true));
    assert_eq!(call(&router, "POST", merge, Some(&of(&head, "merge"))).await.0, StatusCode::CONFLICT);

    // Two issues, with the next numbers; merging the second pull request into main closes the one it names.
    for number in [4, 5] {
        let issue = Some(r#"{"title":"Something"}"#);
        let (status, body) = call(&router, "POST", "/api/v1/repos/ada/notes/issues", issue).await;
        assert_eq!((status, json(&body)["number"].as_i64()), (StatusCode::CREATED, Some(number)), "{body}");
    }
    let names = r#"{"body":"Fixes #4, see #5."}"#;
    assert_eq!(call(&router, "PATCH", "/api/v1/repos/ada/notes/pulls/2", Some(names)).await.0, StatusCode::OK);

    // Squashed: one commit on main. Then the other changes the same line: it no longer merges.
    let detail = json(&call(&router, "GET", "/api/v1/repos/ada/notes/pulls/2", None).await.1);
    let squash = of(detail["compare"]["head_commit"].as_str().unwrap(), "squash");
    let (status, body) = call(&router, "POST", "/api/v1/repos/ada/notes/pulls/2/merge", Some(&squash)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let open = json(&call(&router, "GET", "/api/v1/repos/ada/notes/issues", None).await.1);
    assert_eq!((open.as_array().unwrap().len(), open[0]["number"].as_i64()), (1, Some(5)));
    let fixed = json(&call(&router, "GET", "/api/v1/repos/ada/notes/issues/4", None).await.1);
    assert_eq!(fixed["issue"]["state"], "done");
    let detail = json(&call(&router, "GET", "/api/v1/repos/ada/notes/pulls/3", None).await.1);
    assert_eq!(detail["compare"]["mergeable"]["clean"], false);
    assert_eq!(detail["compare"]["mergeable"]["conflicts"][0], "a.txt");
    let squash = of(detail["compare"]["head_commit"].as_str().unwrap(), "squash");
    let (status, body) = call(&router, "POST", "/api/v1/repos/ada/notes/pulls/3/merge", Some(&squash)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.contains("a.txt"), "{body}");

    // Closed and opened again; a merged one is not.
    let close = r#"{"state":"closed"}"#;
    assert_eq!(
        json(&call(&router, "PATCH", "/api/v1/repos/ada/notes/pulls/3", Some(close)).await.1)["state"],
        "closed"
    );
    assert_eq!(call(&router, "GET", "/api/v1/repos/ada/notes/pulls", None).await.1, "[]");
    let all = json(&call(&router, "GET", "/api/v1/repos/ada/notes/pulls?state=all", None).await.1);
    assert_eq!(all.as_array().unwrap().len(), 3);
    let reopen = r#"{"state":"open","title":"Other, again"}"#;
    let reopened = json(&call(&router, "PATCH", "/api/v1/repos/ada/notes/pulls/3", Some(reopen)).await.1);
    assert_eq!((reopened["state"].as_str(), reopened["title"].as_str()), (Some("open"), Some("Other, again")));
    assert_eq!(
        call(&router, "PATCH", "/api/v1/repos/ada/notes/pulls/1", Some(r#"{"state":"open"}"#)).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(call(&router, "GET", "/api/v1/repos/ada/notes/pulls/9", None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn issues_are_for_readers_and_their_state_for_authors_and_writers() {
    use serde_json::json;
    let folder = std::env::temp_dir().join(format!("plektaro-api-issues-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let workspace = Workspace::open(folder.join("data")).unwrap();
    let accounts = Accounts::connect(&folder.join("data"), None).await.unwrap();
    let mut tokens = std::collections::HashMap::new();
    for who in ["ada", "lin", "sam"] {
        accounts.create(who, None, None).await.unwrap();
        tokens.insert(who, format!("Bearer {}", accounts.add_token(who, "test").await.unwrap().1));
    }
    let pulls = Pulls::new(accounts.database().clone());
    let router = router_full(workspace, Mode::Accounts { accounts, login: None }, None, Some(pulls), None, None);
    let ask = |who: &str, method: &str, uri: &str, body: Option<&str>| {
        let auth = tokens.get(who).map(|t| ("authorization", t.as_str()));
        let request = json_request(method, &format!("/api/v1/repos{uri}"), auth, body);
        async {
            let (status, _, body) = send(&router, request).await;
            (status, serde_json::from_str::<serde_json::Value>(&body).unwrap_or_default())
        }
    };
    for repo in [r#"{"owner":"ada","name":"notes"}"#, r#"{"owner":"ada","name":"secret","private":true}"#] {
        assert_eq!(ask("ada", "POST", "", Some(repo)).await.0, StatusCode::CREATED);
    }

    // A private repository's issues are not there for others; a public one's everyone sees, and people open them.
    let new = Some(r#"{"title":"It breaks","body":"Often."}"#);
    assert_eq!(ask("lin", "POST", "/ada/secret/issues", new).await.0, StatusCode::NOT_FOUND);
    assert_eq!(ask("lin", "GET", "/ada/secret/issues", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(ask("lin", "GET", "/ada/secret/labels", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(ask("", "POST", "/ada/notes/issues", new).await.0, StatusCode::UNAUTHORIZED);
    let (status, made) = ask("lin", "POST", "/ada/notes/issues", new).await;
    assert_eq!((status, &made["number"], &made["author"]), (StatusCode::CREATED, &json!(1), &json!("lin")));
    assert_eq!(ask("", "GET", "/ada/notes/issues/1", None).await.1["issue"]["title"], "It breaks");
    let said = Some(r#"{"body":"Here too"}"#);
    assert_eq!(ask("", "POST", "/ada/notes/issues/1/comments", said).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(ask("sam", "POST", "/ada/notes/issues/1/comments", said).await.0, StatusCode::CREATED);

    // Nor is its archive; git's credentials open it, as they do for a clone.
    let archive = async |who: &str| {
        let auth = tokens.get(who).map(|t| ("authorization", t.as_str()));
        let (status, _, body) = send(&router, json_request("GET", "/ada/secret/archive/main.tar.gz", auth, None)).await;
        (status, body)
    };
    assert_eq!(archive("").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(archive("lin").await, (StatusCode::NOT_FOUND, "no such repository\n".into()));
    assert_eq!(archive("ada").await, (StatusCode::NOT_FOUND, "no branch, tag or commit main\n".into()));

    // Labels are for those who may write.
    let look = Some(r#"{"color":"d73a4a"}"#);
    assert_eq!(ask("lin", "PUT", "/ada/notes/labels/bug", look).await.0, StatusCode::FORBIDDEN);
    assert_eq!(ask("ada", "PUT", "/ada/notes/labels/bug", look).await.0, StatusCode::OK);
    let labels = Some(r#"{"labels":["bug"]}"#);
    assert_eq!(ask("lin", "PATCH", "/ada/notes/issues/1", labels).await.0, StatusCode::FORBIDDEN);
    assert_eq!(ask("ada", "PATCH", "/ada/notes/issues/1", labels).await.0, StatusCode::OK);
    assert_eq!(ask("lin", "DELETE", "/ada/notes/labels/bug", None).await.0, StatusCode::FORBIDDEN);

    // The author and writers change and close it, others do not.
    let done = Some(r#"{"state":"done"}"#);
    assert_eq!(ask("", "PATCH", "/ada/notes/issues/1", done).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(ask("sam", "PATCH", "/ada/notes/issues/1", done).await.0, StatusCode::FORBIDDEN);
    let (status, closed) = ask("lin", "PATCH", "/ada/notes/issues/1", done).await;
    assert_eq!((status, &closed["state"], &closed["closed_by"]), (StatusCode::OK, &json!("done"), &json!("lin")));
    let (status, open) = ask("ada", "PATCH", "/ada/notes/issues/1", Some(r#"{"state":"open"}"#)).await;
    assert_eq!((status, &open["state"], &open["labels"]), (StatusCode::OK, &json!("open"), &json!(["bug"])));
    assert_eq!(ask("", "GET", "/ada/notes/issues?state=what", None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(ask("", "GET", "/ada/notes/issues?label=bug", None).await.1.as_array().unwrap().len(), 1);
    assert_eq!(ask("", "GET", "/ada/notes/issues/9", None).await.0, StatusCode::NOT_FOUND);
    let _ = std::fs::remove_dir_all(&folder);
}
